/*
 * agg/expr/str.c - the computed keys and arguments of the scan (agg/expr/str.h).
 */
#include "postgres.h"

#include "core/cpu.h"
#include "core/popcount.h"

#include "agg/ht/ht.h"
#include "agg/expr/str.h"

#if defined(__x86_64__)
#include <immintrin.h>

SIFT_TARGET_AVX2 static uint32
utf8_len_avx2(const uint8 *p, uint32 len)
{
	const __m256i bound = _mm256_set1_epi8(-0x40);
	uint32		cont = 0,
				i = 0;

	for (; i + 32 <= len; i += 32)
		cont += (uint32) __builtin_popcount((uint32) _mm256_movemask_epi8(_mm256_cmpgt_epi8(bound, _mm256_loadu_si256((const __m256i *) (p + i)))));
	if (i + 16 <= len)
	{
		cont += (uint32) __builtin_popcount((uint32) _mm_movemask_epi8(_mm_cmpgt_epi8(_mm256_castsi256_si128(bound), _mm_loadu_si128((const __m128i *) (p + i)))));
		i += 16;
	}
	for (; i < len; i++)
		cont += (p[i] & 0xC0) == 0x80;
	return len - cont;
}

SIFT_TARGET_AVX512 static uint32
utf8_len_avx512(const uint8 *p, uint32 len)
{
	const __m512i bound = _mm512_set1_epi8(-0x40);
	uint32		cont = 0,
				i = 0;

	for (; i + 64 <= len; i += 64)
		cont += (uint32) _mm_popcnt_u64((uint64) _mm512_cmpgt_epi8_mask(bound, _mm512_loadu_si512((const void *) (p + i))));
	for (; i < len; i++)
		cont += (p[i] & 0xC0) == 0x80;
	return len - cont;
}

SIFT_TARGET_AVX2 static void
fold_ascii_upper_avx2(const uint8 *src, uint8 *dst, size_t len)
{
	const __m256i sub_a = _mm256_set1_epi8((char) ('a' - 128));
	const __m256i bound = _mm256_set1_epi8((char) (-128 + 26));
	const __m256i bit20 = _mm256_set1_epi8(0x20);
	size_t		i = 0;

	for (; i + 32 <= len; i += 32)
	{
		__m256i		v = _mm256_loadu_si256((const __m256i *) (src + i));
		__m256i		is_lo = _mm256_cmpgt_epi8(bound, _mm256_sub_epi8(v, sub_a));

		_mm256_storeu_si256((__m256i *) (dst + i), _mm256_andnot_si256(_mm256_and_si256(is_lo, bit20), v));
	}
	if (i + 16 <= len)
	{
		__m128i		v = _mm_loadu_si128((const __m128i *) (src + i));
		__m128i		is_lo = _mm_cmpgt_epi8(_mm256_castsi256_si128(bound), _mm_sub_epi8(v, _mm256_castsi256_si128(sub_a)));

		_mm_storeu_si128((__m128i *) (dst + i), _mm_andnot_si128(_mm_and_si128(is_lo, _mm256_castsi256_si128(bit20)), v));
		i += 16;
	}
	for (; i < len; i++)
	{
		uint8		b = src[i];

		dst[i] = (b >= 'a' && b <= 'z') ? (uint8) (b - 32) : b;
	}
}

SIFT_TARGET_AVX512 static void
fold_ascii_upper_avx512(const uint8 *src, uint8 *dst, size_t len)
{
	const __m512i va = _mm512_set1_epi8('a');
	const __m512i vz = _mm512_set1_epi8('z');
	const __m512i bit20 = _mm512_set1_epi8(0x20);
	size_t		i = 0;

	for (; i + 64 <= len; i += 64)
	{
		__m512i		v = _mm512_loadu_si512((const void *) (src + i));
		__mmask64	is_lo = _mm512_cmpge_epu8_mask(v, va) & _mm512_cmple_epu8_mask(v, vz);

		_mm512_storeu_si512((void *) (dst + i), _mm512_mask_sub_epi8(v, is_lo, v, bit20));
	}
	if (i < len)
		fold_ascii_upper_avx2(src + i, dst + i, len - i);
}
#elif defined(SIFT_HAVE_NEON)
#include <arm_neon.h>

static uint32
utf8_len_neon(const uint8 *p, uint32 len)
{
	const int8x16_t bound = vdupq_n_s8(-0x40);
	uint32		cont = 0,
				i = 0;

	for (; i + 16 <= len; i += 16)
	{
		uint8x16_t	m = vcltq_s8(vld1q_s8((const int8 *) (p + i)), bound);

		cont += (uint32) vaddvq_u8(vshrq_n_u8(m, 7));
	}
	for (; i < len; i++)
		cont += (p[i] & 0xC0) == 0x80;
	return len - cont;
}

static void
fold_ascii_upper_neon(const uint8 *src, uint8 *dst, size_t len)
{
	const uint8x16_t va = vdupq_n_u8('a'),
				vz = vdupq_n_u8('z'),
				b20 = vdupq_n_u8(0x20);
	size_t		i = 0;

	for (; i + 16 <= len; i += 16)
	{
		uint8x16_t	v = vld1q_u8(src + i);
		uint8x16_t	is_lo = vandq_u8(vcgeq_u8(v, va), vcleq_u8(v, vz));

		vst1q_u8(dst + i, vbicq_u8(v, vandq_u8(is_lo, b20)));
	}
	for (; i < len; i++)
	{
		uint8		b = src[i];

		dst[i] = (b >= 'a' && b <= 'z') ? (uint8) (b - 32) : b;
	}
}
#endif

static uint32
utf8_len_scalar(const uint8 *p, uint32 len)
{
	uint32		cont = 0,
				i = 0;

	for (; i + 8 <= len; i += 8)
	{
		uint64		w;

		memcpy(&w, p + i, 8);
		if (w & UINT64CONST(0x8080808080808080))
			cont += sift_pc64(w & ~(w << 1) & UINT64CONST(0x8080808080808080));
	}
	for (; i < len; i++)
		cont += (p[i] & 0xC0) == 0x80;
	return len - cont;
}

static void
fold_ascii_upper_scalar(const uint8 *src, uint8 *dst, size_t len)
{
	for (size_t i = 0; i < len; i++)
	{
		uint8		b = src[i];

		dst[i] = (b >= 'a' && b <= 'z') ? (uint8) (b - 32) : b;
	}
}

typedef uint32 (*SiftUtf8LenFn) (const uint8 *p, uint32 len);
typedef void (*SiftFoldUpperFn) (const uint8 *src, uint8 *dst, size_t len);
static SiftUtf8LenFn utf8_len_fn = utf8_len_scalar;
static SiftFoldUpperFn fold_upper_fn = fold_ascii_upper_scalar;

static void
vx_str_rebind(const SiftCpu *cpu)
{
#if defined(__x86_64__)
	if (cpu->active >= SIFT_SIMD_AVX512 && (cpu->flags & SIFT_CPU_AVX512))
	{
		utf8_len_fn = utf8_len_avx512;
		fold_upper_fn = fold_ascii_upper_avx512;
	}
	else if (cpu->active >= SIFT_SIMD_AVX2 && (cpu->flags & SIFT_CPU_AVX2))
	{
		utf8_len_fn = utf8_len_avx2;
		fold_upper_fn = fold_ascii_upper_avx2;
	}
	else
	{
		utf8_len_fn = utf8_len_scalar;
		fold_upper_fn = fold_ascii_upper_scalar;
	}
#elif defined(SIFT_HAVE_NEON)
	if (cpu->active >= SIFT_SIMD_NEON && (cpu->flags & SIFT_CPU_NEON))
	{
		utf8_len_fn = utf8_len_neon;
		fold_upper_fn = fold_ascii_upper_neon;
	}
	else
	{
		utf8_len_fn = utf8_len_scalar;
		fold_upper_fn = fold_ascii_upper_scalar;
	}
#else
	(void) cpu;
	utf8_len_fn = utf8_len_scalar;
	fold_upper_fn = fold_ascii_upper_scalar;
#endif
}

void
sift_vx_str_init(void)
{
	static bool done;

	if (done)
		return;
	done = true;
	sift_cpu_register(vx_str_rebind);
}

uint32
sift_vx_utf8_len(const uint8 *p, uint32 len)
{
	if (len < 16)
		return utf8_len_scalar(p, len);
	return utf8_len_fn(p, len);
}

void
sift_vx_fold_ascii_upper(const uint8 *src, uint8 *dst, size_t len)
{
	fold_upper_fn(src, dst, len);
}

bool
sift_vx_url_host(const uint8 *p, uint32 len, const uint8 **host, uint32 *hlen)
{
	uint32		off;
	const uint8 *rest,
			   *slash;
	uint32		rn,
				q;

	*host = p;
	*hlen = len;
	if (len >= 7 && memcmp(p, "http://", 7) == 0)
		off = 7;
	else if (len >= 8 && memcmp(p, "https://", 8) == 0)
		off = 8;
	else
		return false;
	rest = p + off;
	rn = len - off;
	slash = memchr(rest, '/', rn);
	if (slash == NULL || slash == rest)
		return false;
	q = (uint32) (slash - rest);
	if (q > 4 && memcmp(rest, "www.", 4) == 0)
	{
		*host = rest + 4;
		*hlen = q - 4;
	}
	else
	{
		*host = rest;
		*hlen = q;
	}
	return true;
}

SiftStrView
sift_vx_strview(const uint8 *p, uint32 len)
{
	SiftStrView v = {.len = len};

	if (len == 0)
		return v;
	memcpy(v.prefix, p, Min(len, 4));
	if (len <= 12)
		memcpy(v.u.tail, p + 4, len > 4 ? len - 4 : 0);
	else
		v.u.ptr = (const char *) p;
	return v;
}

void
sift_vx_out_init_sized(SiftVxOut *o, MemoryContext cx, Size elem_bytes)
{
	*o = (SiftVxOut) {0};
	o->data = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * elem_bytes + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
}

void
sift_vx_out_init(SiftVxOut *o, MemoryContext cx)
{
	sift_vx_out_init_sized(o, cx, sizeof(SiftI256));
}

static inline bool
valid_at(const SiftVec *v, uint16 r)
{
	return v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1);
}

#define FOR_ACTIVE(bs, r) \
	for (uint16 w_ = 0; w_ < ((bs)->n_raw + 63) / 64; w_++) \
		for (uint64 bits_ = (bs)->mask[w_]; bits_ != 0; bits_ &= bits_ - 1) \
			for (uint16 r = (uint16) (w_ * 64 + __builtin_ctzll(bits_)), once_ = 1; once_; once_ = 0)

static void
set_valid(SiftVxOut *o, uint16 r, bool valid)
{
	o->valid[r >> 6] = (o->valid[r >> 6] & ~(UINT64CONST(1) << (r & 63))) | ((uint64) valid << (r & 63));
}

/* extract of the unit and period of the call: the divisions are by constants, which the compiler turns into multiplications when it inlines this for the common units */
static inline __attribute__((always_inline)) bool
extract_rows(const SiftVec *src, const SiftBatchSel *bs, SiftVxOut *o, int64 unit_us)
{
	int64	   *oi = o->data;
	bool		all_ok = true;

	FOR_ACTIVE(bs, r)
	{
		int64		x = 0;
		const bool	ok = valid_at(src, r) && sift_vx_extract_one(sift_vec_int(src, r), unit_us, &x);

		oi[r] = x;
		set_valid(o, r, ok);
		all_ok &= ok;
	}
	return all_ok;
}

/* whether every active row has a value */
static bool
extract_batch(const SiftAggDerive *d, const SiftVec *src, const SiftBatchSel *bs, SiftVxOut *o)
{
	if (d->aux == 60000000)
		return extract_rows(src, bs, o, 60000000);
	if (d->aux == INT64CONST(3600000000))
		return extract_rows(src, bs, o, INT64CONST(3600000000));
	return extract_rows(src, bs, o, d->aux);
}

void
sift_vx_derive(const SiftAggDerive *d, const SiftVec *src, SiftVec *const *cond, const SiftBatchSel *bs, SiftVxOut *o)
{
	const SiftStrView *sv = (const SiftStrView *) src->data;
	SiftStrView *ov = o->data;
	int64	   *oi = o->data;
	const SiftStrView else_view = sift_vx_strview(d->else_bytes, d->else_len);
	const bool	all_valid = bs->all_active && src->all_valid;

	memset(o->valid, 0, sizeof(o->valid));
	switch (d->kind)
	{
		case SVD_STRLEN:
			{
				const uint16 nw = (bs->n_raw + 63) / 64;

				for (uint16 w = 0; w < nw; w++)
				{
					uint64		m = bs->mask[w];
					uint64		v = src->all_valid ? m : (m & src->valid[w]);

					o->valid[w] = v;
					for (uint64 inv = m & ~v; inv != 0; inv &= inv - 1)
						oi[w * 64 + __builtin_ctzll(inv)] = 0;
				}
				if (!d->utf8)
				{
					if (all_valid)
						for (uint16 r = 0; r < bs->n_raw; r++)
							oi[r] = sv[r].len;
					else
						for (uint16 w = 0; w < nw; w++)
							for (uint64 v = o->valid[w]; v != 0; v &= v - 1)
							{
								const uint16 r = (uint16) (w * 64 + __builtin_ctzll(v));

								oi[r] = sv[r].len;
							}
				}
				else
					for (uint16 w = 0; w < nw; w++)
						for (uint64 v = o->valid[w]; v != 0; v &= v - 1)
						{
							const uint16 r = (uint16) (w * 64 + __builtin_ctzll(v));

							oi[r] = sift_vx_utf8_len(sift_strview_bytes(&sv[r]), sv[r].len);
						}
			}
			o->vec = (SiftVec) {.data = o->data,.valid = o->valid,.len = bs->n_raw,.all_valid = all_valid,.dense = true,.type = SVEC_I64};
			break;
		case SVD_URL_HOST:
			FOR_ACTIVE(bs, r)
			{
				const bool	ok = valid_at(src, r);
				const uint8 *host;
				uint32		hlen;

				if (ok && sift_vx_url_host(sift_strview_bytes(&sv[r]), sv[r].len, &host, &hlen))
					ov[r] = sift_vx_strview(host, hlen);
				else
					ov[r] = sv[r];
				set_valid(o, r, ok);
			}
			o->vec = (SiftVec) {.data = o->data,.valid = o->valid,.len = bs->n_raw,.all_valid = all_valid,.dense = true,.type = SVEC_STRVIEW};
			break;
		case SVD_EXTRACT:
			o->vec = (SiftVec) {.data = o->data,.valid = o->valid,.len = bs->n_raw,.all_valid = extract_batch(d, src, bs, o) && bs->all_active,.dense = true,.type = SVEC_I64};
			break;
		case SVD_CASE_STR:
			FOR_ACTIVE(bs, r)
			{
				bool		hold = true;

				for (int i = 0; i < d->ncond && hold; i++)
					hold = valid_at(cond[i], r) && sift_vec_int(cond[i], r) == d->cval[i];
				ov[r] = hold ? sv[r] : else_view;
				set_valid(o, r, !hold || valid_at(src, r));
			}
			o->vec = (SiftVec) {.data = o->data,.valid = o->valid,.len = bs->n_raw,.all_valid = all_valid,.dense = true,.type = SVEC_STRVIEW};
			break;
		default:
			break;
	}
}

void
sift_vx_affine_check(const SiftAggSpec *spec, const SiftVec *key, const SiftBatchSel *bs)
{
	FOR_ACTIVE(bs, r)
	{
		if (valid_at(key, r))
		{
			const int64 x = sift_vec_int(key, r);

			if (!sift_vx_affine_holds(spec, x))
				ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg(spec->aff_type == INT8OID ? "bigint out of range" : "integer out of range")));
		}
	}
}
