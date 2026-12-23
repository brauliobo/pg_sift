/*
 * col/codec/kern.c - scalar kernels of the chunk codec (the specification every SIMD level matches bit for bit), the decimal power
 * tables and the dispatch.
 */

#include "col/codec/int.h"

const double sift_cc_p10[19] = {1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18};
const float sift_cc_p10f[11] = {1e0f, 1e1f, 1e2f, 1e3f, 1e4f, 1e5f, 1e6f, 1e7f, 1e8f, 1e9f, 1e10f};

const SiftCcKernels *sift_cck = &sift_cc_kernels_scalar;

static void
unpack32_scalar(const uint32 *src, uint32 W, uint32 rows, uint32 base, uint32 *dst)
{
	uint32		mask = W >= 32 ? ~0u : (1u << W) - 1;

	if (W == 0)
	{
		for (uint64 i = 0; i < (uint64) rows * 32; i++)
			dst[i] = base;
		return;
	}
	while (rows)
	{
		uint32		R = rows > 32 ? 32 : rows;

		for (uint32 r = 0; r < R; r++)
		{
			uint32		bp = r * W,
						s = bp & 31;
			const uint32 *a = src + (size_t) (bp >> 5) * 32;

			for (uint32 l = 0; l < 32; l++)
			{
				uint32		x = sift_cc_ld32(a + l) >> s;

				if (s + W > 32)
					x |= sift_cc_ld32(a + 32 + l) << (32 - s);
				dst[r * 32 + l] = base + (x & mask);
			}
		}
		src += R == 32 ? (size_t) 32 * W : (size_t) 32 * ((R * W + 31) / 32);
		dst += R * 32;
		rows -= R;
	}
}

static void
pack32_scalar(const uint32 *src, uint32 W, uint32 rows, uint32 *dst)
{
	if (W == 0)
		return;
	while (rows)
	{
		uint32		R = rows > 32 ? 32 : rows;

		for (uint32 r = 0; r < R; r++)
		{
			uint32		bp = r * W,
						s = bp & 31;
			uint32	   *o = dst + (size_t) (bp >> 5) * 32;
			const uint32 *v = src + r * 32;

			for (uint32 l = 0; l < 32; l++)
			{
				uint32		x = v[l];

				o[l] |= x << s;
				if (s + W > 32)
					o[32 + l] |= x >> (32 - s);
			}
		}
		src += R * 32;
		dst += R == 32 ? (size_t) 32 * W : (size_t) 32 * ((R * W + 31) / 32);
		rows -= R;
	}
}

static void
i64_stats_delta_scalar(const int64 *v, uint32 n, int64 *mn, int64 *mx, int64 *dmin, int64 *dmax, uint32 *nruns)
{
	int64		lo,
				hi,
				dlo = INT64_MAX,
				dhi = INT64_MIN;
	uint32		runs = 1;

	if (n <= 1)
	{
		*mn = *mx = n ? v[0] : 0;
		*dmin = *dmax = 0;
		*nruns = n;
		return;
	}
	lo = hi = v[0];
	for (uint32 i = 1; i < n; i++)
	{
		int64		d = (int64) ((uint64) v[i] - (uint64) v[i - 1]);

		lo = v[i] < lo ? v[i] : lo;
		hi = v[i] > hi ? v[i] : hi;
		dlo = d < dlo ? d : dlo;
		dhi = d > dhi ? d : dhi;
		runs += d != 0;
	}
	*mn = lo;
	*mx = hi;
	*dmin = dlo;
	*dmax = dhi;
	*nruns = runs;
}

static void
sub_base_u32_scalar(const int64 *v, uint32 n, int64 base, uint32 *dst)
{
	for (uint32 i = 0; i < n; i++)
		dst[i] = (uint32) ((uint64) v[i] - (uint64) base);
}

static void
delta_u32_scalar(const int64 *v, uint32 n, int64 dmin, uint32 *dst)
{
	if (n == 0)
		return;
	dst[0] = 0;
	for (uint32 i = 1; i < n; i++)
		dst[i] = (uint32) ((uint64) v[i] - (uint64) v[i - 1] - (uint64) dmin);
}

static void
unpack_range32_scalar(const uint32 *src, uint32 W, uint32 rows, uint32 lo, uint32 span, uint64 *bits)
{
	uint32		mask = W >= 32 ? ~0u : (1u << W) - 1;
	uint32		row = 0;

	for (uint32 w = 0; w < (rows + 1) / 2; w++)
		bits[w] = 0;
	while (row < rows)
	{
		uint32		R = rows - row > 32 ? 32 : rows - row;

		for (uint32 r = 0; r < R; r++, row++)
		{
			uint32		bp = r * W,
						s = bp & 31,
						m = 0;
			const uint32 *a = src + (size_t) (bp >> 5) * 32;

			for (uint32 l = 0; l < 32; l++)
			{
				uint32		x = W ? sift_cc_ld32(a + l) >> s : 0;

				if (W && s + W > 32)
					x |= sift_cc_ld32(a + 32 + l) << (32 - s);
				m |= (uint32) (((x & mask) - lo) <= span) << l;
			}
			bits[row / 2] |= (uint64) m << ((row & 1) * 32);
		}
		src += R == 32 ? (size_t) 32 * W : (size_t) 32 * ((R * W + 31) / 32);
	}
}

static void
prefix32_scalar(const uint32 *a, uint32 n, uint32 *dst, uint32 first, uint32 add)
{
	uint32		run = first;

	if (n == 0)
		return;
	dst[0] = run;
	for (uint32 i = 1; i < n; i++)
	{
		run += a[i] + add;
		dst[i] = run;
	}
}

static void
prefix64_scalar(const uint32 *a, uint32 n, int64 *dst, int64 first, int64 add)
{
	uint64		run = (uint64) first;

	if (n == 0)
		return;
	dst[0] = (int64) run;
	for (uint32 i = 1; i < n; i++)
	{
		run += (uint64) a[i] + (uint64) add;
		dst[i] = (int64) run;
	}
}

static uint32
max32_scalar(const uint32 *a, uint32 n)
{
	uint32		m = 0;

	for (uint32 i = 0; i < n; i++)
		m = a[i] > m ? a[i] : m;
	return m;
}

static void
alp_keys_f8_scalar(int64 *dst, const uint32 *u, uint32 n, int64 dbase, double div)
{
	for (uint32 i = 0; i < n; i++)
		dst[i] = sift_col_f8_key((double) (int64) ((uint64) dbase + u[i]) / div);
}

static void
alp_keys_f4_scalar(int64 *dst, const uint32 *u, uint32 n, int64 dbase, float div)
{
	for (uint32 i = 0; i < n; i++)
		dst[i] = sift_col_f8_key((double) ((float) (int32) (uint32) ((uint64) dbase + u[i]) / div));
}

static void
alp_f8_scalar(double *dst, const uint32 *u, uint32 n, int64 dbase, double div)
{
	for (uint32 i = 0; i < n; i++)
		dst[i] = (double) (int64) ((uint64) dbase + u[i]) / div;
}

static void
alp_f4_scalar(double *dst, const uint32 *u, uint32 n, int64 dbase, float div)
{
	for (uint32 i = 0; i < n; i++)
		dst[i] = (double) ((float) (int32) (uint32) ((uint64) dbase + u[i]) / div);
}

static void
scale32_scalar(uint32 *a, uint32 n, uint32 base, uint32 mul)
{
	for (uint32 i = 0; i < n; i++)
		a[i] = base + mul * a[i];
}

static void
scale64_scalar(int64 *a, uint32 n, int64 base, int64 mul)
{
	for (uint32 i = 0; i < n; i++)
		a[i] = (int64) ((uint64) base + (uint64) mul * (uint64) a[i]);
}

static void
rle_expand32_scalar(const uint32 *vals, const uint32 *lens, uint32 nruns, uint32 *dst)
{
	for (uint32 r = 0; r < nruns; r++)
		for (uint32 j = 0; j < lens[r]; j++)
			*dst++ = vals[r];
}

#define RANGE_SCALAR(name, T) \
void \
name(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits) \
{ \
	const T    *p = a; \
	const T		l = (T) lo, \
				s = (T) span; \
	for (uint32 w = 0; w < SIFT_CC_BIT_WORDS(n); w++) \
	{ \
		uint64		m = 0; \
		for (uint32 i = w * 64, e = Min(n, i + 64); i < e; i++) \
			m |= (uint64) ((T) (p[i] - l) <= s) << (i & 63); \
		bits[w] = m; \
	} \
	sift_cc_zero_pad(bits, SIFT_CC_BIT_WORDS(n), n); \
}

RANGE_SCALAR(sift_cc_range_u8_scalar, uint8)
RANGE_SCALAR(sift_cc_range_u16_scalar, uint16)
RANGE_SCALAR(sift_cc_range_u32_scalar, uint32)
RANGE_SCALAR(sift_cc_range_u64_scalar, uint64)

#define FOR_I64_SCALAR(name, T) \
void \
name(const void *a, uint32 n, int64 base, int64 *dst) \
{ \
	const uint8 *p = a; \
	for (uint32 i = 0; i < n; i++) \
	{ \
		T			v; \
		memcpy(&v, p + (size_t) i * sizeof(T), sizeof(T)); \
		dst[i] = (int64) ((uint64) base + (uint64) v); \
	} \
}

FOR_I64_SCALAR(sift_cc_for_i64_u8_scalar, uint8)
FOR_I64_SCALAR(sift_cc_for_i64_u16_scalar, uint16)
FOR_I64_SCALAR(sift_cc_for_i64_u32_scalar, uint32)
FOR_I64_SCALAR(sift_cc_for_i64_u64_scalar, uint64)

#define FOR_SEL_SCALAR(name, T) \
void \
name(const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst) \
{ \
	const uint8 *p = a; \
	for (uint32 k = 0; k < n; k++) \
	{ \
		T			v; \
		memcpy(&v, p + (size_t) idx[k] * sizeof(T), sizeof(T)); \
		dst[k] = (int64) ((uint64) base + (uint64) v); \
	} \
}

FOR_SEL_SCALAR(sift_cc_for_sel_u8_scalar, uint8)
FOR_SEL_SCALAR(sift_cc_for_sel_u16_scalar, uint16)
FOR_SEL_SCALAR(sift_cc_for_sel_u32_scalar, uint32)
FOR_SEL_SCALAR(sift_cc_for_sel_u64_scalar, uint64)

void
sift_cc_gather_u32_scalar(const uint32 *a, const uint32 *idx, uint32 n, uint32 *dst)
{
	for (uint32 k = 0; k < n; k++)
		dst[k] = a[idx[k]];
}

void
sift_cc_f8_from_keys_scalar(int64 *a, uint32 n)
{
	for (uint32 i = 0; i < n; i++)
	{
		uint64		k = (uint64) a[i];

		a[i] = (int64) (k ^ ((uint64) ((int64) k >> 63) >> 1));
	}
}

void
sift_cc_bss_decode_f8_scalar(const uint8 *planes, uint32 nvals, uint32 k0, uint32 n, double *out)
{
	for (uint32 i = 0; i < n; i++)
		for (uint32 b = 0; b < 8; b++)
			((uint8 *) &out[i])[b] = planes[(uint64) b * nvals + k0 + i];
}

void
sift_cc_bss_encode_f8_scalar(const double *vals, uint32 n, uint8 *planes)
{
	for (uint32 i = 0; i < n; i++)
		for (uint32 b = 0; b < 8; b++)
			planes[(uint64) b * n + i] = ((const uint8 *) &vals[i])[b];
}

void
sift_cc_bytes_to_bits_scalar(const uint8 *flags, uint32 n, bool invert, uint8 *out)
{
	const uint32 nbytes = (n + 7) / 8;

	memset(out, 0, nbytes);
	for (uint32 i = 0; i < n; i++)
		if ((flags[i] != 0) != invert)
			out[i >> 3] |= (uint8) (1U << (i & 7));
}

uint32
sift_cc_count_nonzero_u8_scalar(const uint8 *a, uint32 n)
{
	uint32		c = 0;

	for (uint32 i = 0; i < n; i++)
		c += a[i] != 0;
	return c;
}

static inline uint64
alprd_bits_scalar(const uint8 *p, uint64 len, uint64 at, uint8 w)
{
	uint64		byte = at >> 3,
				acc = 0;

	memcpy(&acc, p + byte, Min(sizeof(acc), len - byte));
#ifdef WORDS_BIGENDIAN
	acc = __builtin_bswap64(acc);
#endif
	return (acc >> (at & 7)) & ((UINT64CONST(1) << w) - 1);
}

bool
sift_cc_alprd_decode_f8_scalar(const uint8 *codes, uint64 clen, const uint8 *rights, uint64 rlen,
							   const uint16 *dict, uint8 nd, uint8 rb, uint8 tz,
							   uint32 k0, uint32 n, double *out)
{
	for (uint32 i = 0; i < n; i++)
	{
		const uint32 row = k0 + i;
		const uint64 code = alprd_bits_scalar(codes, clen, (uint64) row * 3, 3);
		uint64		u;

		if (code >= (uint64) nd)
			return false;
		u = (((uint64) dict[code] << rb) | alprd_bits_scalar(rights, rlen, (uint64) row * rb, rb)) << tz;
		memcpy(&out[i], &u, sizeof(double));
	}
	return true;
}

const SiftCcKernels sift_cc_kernels_scalar = {
	.unpack32 = unpack32_scalar,
	.pack32 = pack32_scalar,
	.i64_stats_delta = i64_stats_delta_scalar,
	.sub_base_u32 = sub_base_u32_scalar,
	.delta_u32 = delta_u32_scalar,
	.unpack_range32 = unpack_range32_scalar,
	.prefix32 = prefix32_scalar,
	.prefix64 = prefix64_scalar,
	.max32 = max32_scalar,
	.alp_keys_f8 = alp_keys_f8_scalar,
	.alp_keys_f4 = alp_keys_f4_scalar,
	.rle_expand32 = rle_expand32_scalar,
	.scale32 = scale32_scalar,
	.scale64 = scale64_scalar,
	.alp_f8 = alp_f8_scalar,
	.alp_f4 = alp_f4_scalar,
	.range = {sift_cc_range_u8_scalar, sift_cc_range_u16_scalar, sift_cc_range_u32_scalar, sift_cc_range_u64_scalar},
	.for_i64 = {sift_cc_for_i64_u8_scalar, sift_cc_for_i64_u16_scalar, sift_cc_for_i64_u32_scalar, sift_cc_for_i64_u64_scalar},
	.for_i64_sel = {sift_cc_for_sel_u8_scalar, sift_cc_for_sel_u16_scalar, sift_cc_for_sel_u32_scalar, sift_cc_for_sel_u64_scalar},
	.gather_u32 = sift_cc_gather_u32_scalar,
	.f8_from_keys = sift_cc_f8_from_keys_scalar,
	.bss_decode_f8 = sift_cc_bss_decode_f8_scalar,
	.bss_encode_f8 = sift_cc_bss_encode_f8_scalar,
	.bytes_to_bits = sift_cc_bytes_to_bits_scalar,
	.count_nonzero_u8 = sift_cc_count_nonzero_u8_scalar,
	.alprd_decode_f8 = sift_cc_alprd_decode_f8_scalar,
};

#if defined(SIFT_HAVE_NEON)
const SiftCcKernels sift_cc_kernels_neon = {
	.unpack32 = sift_cc_unpack32_neon,
	.pack32 = sift_cc_pack32_neon,
	.i64_stats_delta = sift_cc_i64_stats_delta_neon,
	.sub_base_u32 = sift_cc_sub_base_u32_neon,
	.delta_u32 = sift_cc_delta_u32_neon,
	.unpack_range32 = sift_cc_unpack_range32_neon,
	.prefix32 = sift_cc_prefix32_neon,
	.prefix64 = sift_cc_prefix64_neon,
	.max32 = sift_cc_max32_neon,
	.alp_keys_f8 = sift_cc_alp_keys_f8_neon,
	.alp_keys_f4 = sift_cc_alp_keys_f4_neon,
	.rle_expand32 = sift_cc_rle_expand32_neon,
	.scale32 = sift_cc_scale32_neon,
	.scale64 = sift_cc_scale64_neon,
	.alp_f8 = sift_cc_alp_f8_neon,
	.alp_f4 = sift_cc_alp_f4_neon,
	.range = {sift_cc_range_u8_neon, sift_cc_range_u16_neon, sift_cc_range_u32_neon, sift_cc_range_u64_neon},
	.for_i64 = {sift_cc_for_i64_u8_neon, sift_cc_for_i64_u16_neon, sift_cc_for_i64_u32_neon, sift_cc_for_i64_u64_neon},
	.for_i64_sel = {sift_cc_for_sel_u8_neon, sift_cc_for_sel_u16_neon, sift_cc_for_sel_u32_neon, sift_cc_for_sel_u64_neon},
	.gather_u32 = sift_cc_gather_u32_neon,
	.f8_from_keys = sift_cc_f8_from_keys_neon,
	.bss_decode_f8 = sift_cc_bss_decode_f8_neon,
	.bss_encode_f8 = sift_cc_bss_encode_f8_neon,
	.bytes_to_bits = sift_cc_bytes_to_bits_neon,
	.count_nonzero_u8 = sift_cc_count_nonzero_u8_neon,
	.alprd_decode_f8 = sift_cc_alprd_decode_f8_neon,
};
#endif

const SiftCcKernels *
sift_cc_kernels_for(SiftSimdLevel level)
{
#if defined(SIFT_HAVE_NEON)
	if (level >= SIFT_SIMD_NEON && sift_cpu.detected >= SIFT_SIMD_NEON)
		return &sift_cc_kernels_neon;
#endif
#if defined(__x86_64__)
	if (level > sift_cpu.detected)
		level = sift_cpu.detected;
	if (level == SIFT_SIMD_AVX512)
		return &sift_cc_kernels_avx512;
	if (level == SIFT_SIMD_AVX2)
		return &sift_cc_kernels_avx2;
#endif
	return &sift_cc_kernels_scalar;
}

static void
cc_rebind(const SiftCpu *cpu)
{
	sift_cck = sift_cc_kernels_for(cpu->active);
}

void
sift_cc_kernels_init(void)
{
	sift_cpu_register(cc_rebind);
}
