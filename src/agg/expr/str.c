/*
 * agg/expr/str.c - the computed keys and arguments of the scan (agg/expr/str.h).
 */
#include "postgres.h"

#include "core/cpu.h"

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
	for (; i < len; i++)
		cont += (p[i] & 0xC0) == 0x80;
	return len - cont;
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
#endif

static inline bool
is_ascii(const uint8 *p, uint32 len)
{
	uint64		any = 0;
	uint32		i = 0;

	for (; i + 8 <= len; i += 8)
	{
		uint64		w;

		memcpy(&w, p + i, 8);
		any |= w;
	}
	for (; i < len; i++)
		any |= p[i];
	return (any & UINT64CONST(0x8080808080808080)) == 0;
}

static uint32
utf8_len_scalar(const uint8 *p, uint32 len)
{
	uint32		cont = 0;

	if (is_ascii(p, len))
		return len;
	for (uint32 i = 0; i < len; i++)
		cont += (p[i] & 0xC0) == 0x80;
	return len - cont;
}

typedef uint32 (*SiftUtf8LenFn) (const uint8 *p, uint32 len);
static SiftUtf8LenFn utf8_len_fn = utf8_len_scalar;

static void
vx_str_rebind(const SiftCpu *cpu)
{
#if defined(__x86_64__)
	utf8_len_fn = (cpu->active >= SIFT_SIMD_AVX2 && (cpu->flags & SIFT_CPU_AVX2)) ? utf8_len_avx2 : utf8_len_scalar;
#elif defined(SIFT_HAVE_NEON)
	utf8_len_fn = (cpu->active >= SIFT_SIMD_NEON && (cpu->flags & SIFT_CPU_NEON)) ? utf8_len_neon : utf8_len_scalar;
#else
	utf8_len_fn = utf8_len_scalar;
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
			FOR_ACTIVE(bs, r)
			{
				const bool	ok = valid_at(src, r);

				oi[r] = ok ? sift_vx_strlen(d, sift_strview_bytes(&sv[r]), sv[r].len) : 0;
				set_valid(o, r, ok);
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
