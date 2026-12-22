/*
 * col/codec/neon.c - AArch64 Advanced SIMD kernels of the chunk codec, the width and the compare-to-bits primitive of col/codec/vec.h.
 *
 * Only the slots that win on the target CPU (a test host, ns for 4096 values, scalar -> NEON): unpack32 (W 3..20) 1500 -> 195..250, unpack_range32
 * 1750..2125 -> 312..375, rle_expand32 1125 -> 273, alp_keys_f4 1375 -> 719. The others stay the scalar functions because the compiler already
 * vectorizes them or the NEON loop is slower: max32 and prefix32 tie (105 and 1313 ns), scale32 117 -> 234, scale64 375 -> 688, prefix64 1813 -> 2625,
 * alp_keys_f8 1000 -> 1563, alp_f8 516 -> 1000, alp_f4 438 -> 516.
 */

#include "core/host.h"

#include "col/codec/int.h"
#include "core/neon.h"

#if defined(SIFT_HAVE_NEON)

/* the 32 bits of eight u32 compares: narrowed to bytes and folded, not one add across per vector */
static inline uint32
cc_rowmask_neon(const uint32x4_t *v, uint32x4_t span)
{
	uint8x16_t	z = vdupq_n_u8(0);

	return (uint32) sift_neon_movemask64(sift_neon_pack16(sift_neon_pack32(vcleq_u32(v[0], span), vcleq_u32(v[1], span)), sift_neon_pack32(vcleq_u32(v[2], span), vcleq_u32(v[3], span))),
										 sift_neon_pack16(sift_neon_pack32(vcleq_u32(v[4], span), vcleq_u32(v[5], span)), sift_neon_pack32(vcleq_u32(v[6], span), vcleq_u32(v[7], span))), z, z);
}

#define CC_VB 16
#define CC_FN(x) cc_##x##_neon
#define CC_SHARED(x) sift_cc_##x##_neon
#define CC_FOR_LANES(T) (16 / sizeof(T))
#define CC_ROWMASK(v, span) cc_rowmask_neon((const uint32x4_t *) (v), (uint32x4_t) (span))

#define CC_RANGE_NEON(name, T, vec, dup, W, ld, CMP) \
void \
name(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits) \
{ \
	const vec	l = dup((T) lo), \
				s = dup((T) span); \
	const T    *p_ = a; \
	uint32		i_ = 0; \
	for (; i_ + 64 <= n; i_ += 64) \
		bits[i_ / 64] = SIFT_NEON_WORD(W, ld, p_ + i_, CMP); \
	if (i_ < n) \
	{ \
		T			tmp_[64]; \
		uint32		r_ = n - i_; \
		memcpy(tmp_, p_ + i_, r_ * sizeof(T)); \
		memset(tmp_ + r_, 0, (64 - r_) * sizeof(T)); \
		bits[i_ / 64] = SIFT_NEON_WORD(W, ld, tmp_, CMP) & sift_cc_bit_tail(n, i_ / 64); \
	} \
	sift_cc_zero_pad(bits, SIFT_CC_BIT_WORDS(n), n); \
}

#define CC_CMP_U8(x)	vcleq_u8(vsubq_u8(x, l), s)
#define CC_CMP_U16(x)	vcleq_u16(vsubq_u16(x, l), s)
#define CC_CMP_U32(x)	vcleq_u32(vsubq_u32(x, l), s)
#define CC_CMP_U64(x)	vcleq_u64(vsubq_u64(x, l), s)

CC_RANGE_NEON(sift_cc_range_u8_neon, uint8, uint8x16_t, vdupq_n_u8, 8, vld1q_u8, CC_CMP_U8)
CC_RANGE_NEON(sift_cc_range_u16_neon, uint16, uint16x8_t, vdupq_n_u16, 16, vld1q_u16, CC_CMP_U16)
CC_RANGE_NEON(sift_cc_range_u32_neon, uint32, uint32x4_t, vdupq_n_u32, 32, vld1q_u32, CC_CMP_U32)
CC_RANGE_NEON(sift_cc_range_u64_neon, uint64, uint64x2_t, vdupq_n_u64, 64, vld1q_u64, CC_CMP_U64)

void
sift_cc_gather_u32_neon(const uint32 *a, const uint32 *idx, uint32 n, uint32 *dst)
{
	uint32		i = 0;

	for (; i + 4 <= n; i += 4)
	{
		uint32x4_t	v = vdupq_n_u32(a[idx[i]]);

		v = vsetq_lane_u32(a[idx[i + 1]], v, 1);
		v = vsetq_lane_u32(a[idx[i + 2]], v, 2);
		v = vsetq_lane_u32(a[idx[i + 3]], v, 3);
		vst1q_u32(dst + i, v);
	}
	for (; i < n; i++)
		dst[i] = a[idx[i]];
}

#define CC_FOR_SEL_NEON(W, T) \
void \
sift_cc_for_sel_##W##_neon(const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst) \
{ \
	const T    *p = a; \
	const uint64x2_t vbase = vdupq_n_u64((uint64) base); \
	uint32		i = 0; \
	for (; i + 2 <= n; i += 2) \
	{ \
		uint64x2_t	v = vdupq_n_u64((uint64) p[idx[i]]); \
		v = vsetq_lane_u64((uint64) p[idx[i + 1]], v, 1); \
		vst1q_u64((uint64 *) (dst + i), vaddq_u64(v, vbase)); \
	} \
	for (; i < n; i++) \
		dst[i] = (int64) ((uint64) base + (uint64) p[idx[i]]); \
}

CC_FOR_SEL_NEON(u8, uint8)
CC_FOR_SEL_NEON(u16, uint16)
CC_FOR_SEL_NEON(u32, uint32)
CC_FOR_SEL_NEON(u64, uint64)

#include "col/codec/vec.h"

void
sift_cc_unpack32_neon(const uint32 *src, uint32 W, uint32 rows, uint32 base, uint32 *dst)
{
	cc_unpack32_neon(src, W, rows, base, dst);
}

void
sift_cc_pack32_neon(const uint32 *src, uint32 W, uint32 rows, uint32 *dst)
{
	cc_pack32_neon(src, W, rows, dst);
}

void
sift_cc_i64_stats_delta_neon(const int64 *v, uint32 n, int64 *mn, int64 *mx, int64 *dmin, int64 *dmax, uint32 *nruns)
{
	cc_i64_stats_delta_neon(v, n, mn, mx, dmin, dmax, nruns);
}

void
sift_cc_sub_base_u32_neon(const int64 *v, uint32 n, int64 base, uint32 *dst)
{
	cc_sub_base_u32_neon(v, n, base, dst);
}

void
sift_cc_delta_u32_neon(const int64 *v, uint32 n, int64 dmin, uint32 *dst)
{
	cc_delta_u32_neon(v, n, dmin, dst);
}

void
sift_cc_unpack_range32_neon(const uint32 *src, uint32 W, uint32 rows, uint32 lo, uint32 span, uint64 *bits)
{
	cc_unpack_range32_neon(src, W, rows, lo, span, bits);
}

void
sift_cc_prefix32_neon(const uint32 *a, uint32 n, uint32 *dst, uint32 first, uint32 add)
{
	cc_prefix32_neon(a, n, dst, first, add);
}

void
sift_cc_prefix64_neon(const uint32 *a, uint32 n, int64 *dst, int64 first, int64 add)
{
	cc_prefix64_neon(a, n, dst, first, add);
}

uint32
sift_cc_max32_neon(const uint32 *a, uint32 n)
{
	return cc_max32_neon(a, n);
}

void
sift_cc_alp_keys_f8_neon(int64 *dst, const uint32 *u, uint32 n, int64 dbase, double div)
{
	cc_alp_keys_f8_neon(dst, u, n, dbase, div);
}

void
sift_cc_alp_keys_f4_neon(int64 *dst, const uint32 *u, uint32 n, int64 dbase, float div)
{
	cc_alp_keys_f4_neon(dst, u, n, dbase, div);
}

void
sift_cc_rle_expand32_neon(const uint32 *vals, const uint32 *lens, uint32 nruns, uint32 *dst)
{
	cc_rle_expand32_neon(vals, lens, nruns, dst);
}

void
sift_cc_scale32_neon(uint32 *a, uint32 n, uint32 base, uint32 mul)
{
	cc_scale32_neon(a, n, base, mul);
}

void
sift_cc_scale64_neon(int64 *a, uint32 n, int64 base, int64 mul)
{
	cc_scale64_neon(a, n, base, mul);
}

void
sift_cc_alp_f8_neon(double *dst, const uint32 *u, uint32 n, int64 dbase, double div)
{
	cc_alp_f8_neon(dst, u, n, dbase, div);
}

void
sift_cc_alp_f4_neon(double *dst, const uint32 *u, uint32 n, int64 dbase, float div)
{
	cc_alp_f4_neon(dst, u, n, dbase, div);
}

void
sift_cc_bss_decode_f8_neon(const uint8 *planes, uint32 nvals, uint32 k0, uint32 n, double *out)
{
	uint32		i = 0;

	for (; i + 16 <= n; i += 16)
	{
		uint8x16_t	r[8];
		uint16x8_t	a[8];
		uint32x4_t	b[8];
		static const uint8 lo_idx[4] = {0, 1, 4, 5};
		static const uint8 hi_idx[4] = {2, 3, 6, 7};

		for (int k = 0; k < 8; k++)
			r[k] = vld1q_u8(planes + k0 + (size_t) k * nvals + i);
		for (int k = 0; k < 4; k++)
		{
			a[k * 2] = vreinterpretq_u16_u8(vzip1q_u8(r[k * 2], r[k * 2 + 1]));
			a[k * 2 + 1] = vreinterpretq_u16_u8(vzip2q_u8(r[k * 2], r[k * 2 + 1]));
		}
		b[0] = vreinterpretq_u32_u16(vzip1q_u16(a[0], a[2]));
		b[1] = vreinterpretq_u32_u16(vzip2q_u16(a[0], a[2]));
		b[2] = vreinterpretq_u32_u16(vzip1q_u16(a[4], a[6]));
		b[3] = vreinterpretq_u32_u16(vzip2q_u16(a[4], a[6]));
		b[4] = vreinterpretq_u32_u16(vzip1q_u16(a[1], a[3]));
		b[5] = vreinterpretq_u32_u16(vzip2q_u16(a[1], a[3]));
		b[6] = vreinterpretq_u32_u16(vzip1q_u16(a[5], a[7]));
		b[7] = vreinterpretq_u32_u16(vzip2q_u16(a[5], a[7]));

		for (int k = 0; k < 4; k++)
		{
			vst1q_u8((uint8 *) (out + i + k * 4), vreinterpretq_u8_u32(vzip1q_u32(b[lo_idx[k]], b[hi_idx[k]])));
			vst1q_u8((uint8 *) (out + i + k * 4 + 2), vreinterpretq_u8_u32(vzip2q_u32(b[lo_idx[k]], b[hi_idx[k]])));
		}
	}
	if (i < n)
		sift_cc_bss_decode_f8_scalar(planes, nvals, k0 + i, n - i, out + i);
}

void
sift_cc_bss_encode_f8_neon(const double *vals, uint32 n, uint8 *planes)
{
	uint8	   *p0 = planes,
			   *p1 = p0 + n,
			   *p2 = p1 + n,
			   *p3 = p2 + n,
			   *p4 = p3 + n,
			   *p5 = p4 + n,
			   *p6 = p5 + n,
			   *p7 = p6 + n;
	uint32		i = 0;

	for (; i + 16 <= n; i += 16)
	{
		const uint8x16_t w0 = vld1q_u8((const uint8 *) (vals + i + 0)), w1 = vld1q_u8((const uint8 *) (vals + i + 2));
		const uint8x16_t w2 = vld1q_u8((const uint8 *) (vals + i + 4)), w3 = vld1q_u8((const uint8 *) (vals + i + 6));
		const uint8x16_t w4 = vld1q_u8((const uint8 *) (vals + i + 8)), w5 = vld1q_u8((const uint8 *) (vals + i + 10));
		const uint8x16_t w6 = vld1q_u8((const uint8 *) (vals + i + 12)), w7 = vld1q_u8((const uint8 *) (vals + i + 14));
		const uint8x16_t a0 = vzip1q_u8(w0, w1), a1 = vzip2q_u8(w0, w1);
		const uint8x16_t a2 = vzip1q_u8(w2, w3), a3 = vzip2q_u8(w2, w3);
		const uint8x16_t a4 = vzip1q_u8(w4, w5), a5 = vzip2q_u8(w4, w5);
		const uint8x16_t a6 = vzip1q_u8(w6, w7), a7 = vzip2q_u8(w6, w7);
		const uint32x4_t t0 = vreinterpretq_u32_u8(vzip1q_u8(a0, a1)), t1 = vreinterpretq_u32_u8(vzip2q_u8(a0, a1));
		const uint32x4_t t2 = vreinterpretq_u32_u8(vzip1q_u8(a2, a3)), t3 = vreinterpretq_u32_u8(vzip2q_u8(a2, a3));
		const uint32x4_t t4 = vreinterpretq_u32_u8(vzip1q_u8(a4, a5)), t5 = vreinterpretq_u32_u8(vzip2q_u8(a4, a5));
		const uint32x4_t t6 = vreinterpretq_u32_u8(vzip1q_u8(a6, a7)), t7 = vreinterpretq_u32_u8(vzip2q_u8(a6, a7));
		const uint64x2_t u0 = vreinterpretq_u64_u32(vzip1q_u32(t0, t2)), u1 = vreinterpretq_u64_u32(vzip2q_u32(t0, t2));
		const uint64x2_t u2 = vreinterpretq_u64_u32(vzip1q_u32(t4, t6)), u3 = vreinterpretq_u64_u32(vzip2q_u32(t4, t6));
		const uint64x2_t u4 = vreinterpretq_u64_u32(vzip1q_u32(t1, t3)), u5 = vreinterpretq_u64_u32(vzip2q_u32(t1, t3));
		const uint64x2_t u6 = vreinterpretq_u64_u32(vzip1q_u32(t5, t7)), u7 = vreinterpretq_u64_u32(vzip2q_u32(t5, t7));

		vst1q_u8(p0 + i, vreinterpretq_u8_u64(vzip1q_u64(u0, u2)));
		vst1q_u8(p1 + i, vreinterpretq_u8_u64(vzip2q_u64(u0, u2)));
		vst1q_u8(p2 + i, vreinterpretq_u8_u64(vzip1q_u64(u1, u3)));
		vst1q_u8(p3 + i, vreinterpretq_u8_u64(vzip2q_u64(u1, u3)));
		vst1q_u8(p4 + i, vreinterpretq_u8_u64(vzip1q_u64(u4, u6)));
		vst1q_u8(p5 + i, vreinterpretq_u8_u64(vzip2q_u64(u4, u6)));
		vst1q_u8(p6 + i, vreinterpretq_u8_u64(vzip1q_u64(u5, u7)));
		vst1q_u8(p7 + i, vreinterpretq_u8_u64(vzip2q_u64(u5, u7)));
	}
	for (; i < n; i++)
		for (uint32 b = 0; b < 8; b++)
			planes[(uint64) b * n + i] = ((const uint8 *) &vals[i])[b];
}

void
sift_cc_bytes_to_bits_neon(const uint8 *flags, uint32 n, bool invert, uint8 *out)
{
	const uint8x16_t z = vdupq_n_u8(0);
	uint32		i = 0;

	for (; i + 64 <= n; i += 64)
	{
		uint64		m = sift_neon_movemask64(vceqq_u8(vld1q_u8(flags + i), z),
											 vceqq_u8(vld1q_u8(flags + i + 16), z),
											 vceqq_u8(vld1q_u8(flags + i + 32), z),
											 vceqq_u8(vld1q_u8(flags + i + 48), z));

		if (!invert)
			m = ~m;
		memcpy(out + (i >> 3), &m, 8);
	}
	if (i < n)
		sift_cc_bytes_to_bits_scalar(flags + i, n - i, invert, out + (i >> 3));
}

uint32
sift_cc_count_nonzero_u8_neon(const uint8 *a, uint32 n)
{
	const uint8x16_t one = vdupq_n_u8(1);
	uint32		c = 0;
	uint32		i = 0;

	for (; i + 64 <= n; i += 64)
	{
		uint8x16_t	s = vaddq_u8(vminq_u8(vld1q_u8(a + i), one), vminq_u8(vld1q_u8(a + i + 16), one));

		s = vaddq_u8(s, vaddq_u8(vminq_u8(vld1q_u8(a + i + 32), one), vminq_u8(vld1q_u8(a + i + 48), one)));
		c += (uint32) vaddvq_u8(s);
	}
	return c + sift_cc_count_nonzero_u8_scalar(a + i, n - i);
}

static inline uint64
alprd_ld64_neon(const uint8 *p)
{
	uint64		v;

	memcpy(&v, p, sizeof(v));
	return v;
}

bool
sift_cc_alprd_decode_f8_neon(const uint8 *codes, uint64 clen, const uint8 *rights, uint64 rlen,
							 const uint16 *dict, uint8 nd, uint8 rb, uint8 tz,
							 uint32 k0, uint32 n, double *out)
{
	uint32		i = 0;

	if (rb <= 56 && n >= 8)
	{
		static const int32 sh0[4] = {0, -3, -6, -9};
		static const int32 sh1[4] = {-12, -15, -18, -21};
		const int32x4_t vsh0 = vld1q_s32(sh0);
		const int32x4_t vsh1 = vld1q_s32(sh1);
		const uint32x4_t vmask3 = vdupq_n_u32(7);
		const uint32x4_t vnd = vdupq_n_u32((uint32) nd);
		const uint64x2_t vrmask = vdupq_n_u64((UINT64CONST(1) << rb) - 1);
		const int64x2_t vrb = vdupq_n_s64((int64) rb);
		const int64x2_t vtz = vdupq_n_s64((int64) tz);
		const uint8x8_t vone8 = vdup_n_u8(1);
		uint16		d16[8];
		uint8x16_t	vdict;

		for (int k = 0; k < 8; k++)
			d16[k] = dict[k];
		vdict = vld1q_u8((const uint8 *) d16);
		for (; i + 8 <= n; i += 8)
		{
			const uint32 row = k0 + i;
			const uint64 cbit = (uint64) row * 3;
			const uint64 rbit_last = (uint64) (row + 7) * rb;
			uint64		cw;
			uint32x4_t	vc,
						c0,
						c1;
			uint8x8_t	c8,
						lo_idx,
						hi_idx;
			uint16x8_t	vleft;
			uint32x4_t	vl0,
						vl1;

			if ((cbit >> 3) + 8 > clen || (rbit_last >> 3) + 8 > rlen)
				break;
			cw = alprd_ld64_neon(codes + (cbit >> 3)) >> (cbit & 7);
			vc = vdupq_n_u32((uint32) cw);
			c0 = vandq_u32(vshlq_u32(vc, vsh0), vmask3);
			c1 = vandq_u32(vshlq_u32(vc, vsh1), vmask3);
			if (nd < 8 && (vmaxvq_u32(vcgeq_u32(c0, vnd)) != 0 || vmaxvq_u32(vcgeq_u32(c1, vnd)) != 0))
				return false;
			c8 = vmovn_u16(vcombine_u16(vmovn_u32(c0), vmovn_u32(c1)));
			lo_idx = vadd_u8(c8, c8);
			hi_idx = vadd_u8(lo_idx, vone8);
			vleft = vreinterpretq_u16_u8(vqtbl1q_u8(vdict, vcombine_u8(vzip1_u8(lo_idx, hi_idx), vzip2_u8(lo_idx, hi_idx))));
			vl0 = vmovl_u16(vget_low_u16(vleft));
			vl1 = vmovl_u16(vget_high_u16(vleft));
			for (uint32 g = 0; g < 4; g++)
			{
				const uint64 b0 = (uint64) (row + g * 2) * rb;
				const uint64 b1 = (uint64) (row + g * 2 + 1) * rb;
				const uint64x2_t vraw = vsetq_lane_u64(alprd_ld64_neon(rights + (b1 >> 3)),
													   vdupq_n_u64(alprd_ld64_neon(rights + (b0 >> 3))), 1);
				const int64x2_t vsh = vsetq_lane_s64(-(int64) (b1 & 7), vdupq_n_s64(-(int64) (b0 & 7)), 1);
				const uint64x2_t vr = vandq_u64(vshlq_u64(vraw, vsh), vrmask);
				const uint64x2_t vlp = g == 0 ? vmovl_u32(vget_low_u32(vl0)) :
									   g == 1 ? vmovl_high_u32(vl0) :
									   g == 2 ? vmovl_u32(vget_low_u32(vl1)) :
									   vmovl_high_u32(vl1);
				const uint64x2_t vl = vshlq_u64(vlp, vrb);

				vst1q_u64((uint64 *) (out + i + g * 2), vshlq_u64(vorrq_u64(vl, vr), vtz));
			}
		}
	}
	if (i < n)
		return sift_cc_alprd_decode_f8_scalar(codes, clen, rights, rlen, dict, nd, rb, tz, k0 + i, n - i, out + i);
	return true;
}

#endif
