/*
 * col/granule/cfilt/simd_neon.c - NEON kernels for horizontal bitpacked range, set, dict and delta filters (col/granule/cfilt/simd.h).
 */
#include "core/host.h"
#include "core/cpu.h"
#include "core/neon.h"
#include "col/granule/cfilt/simd.h"

#if defined(SIFT_HAVE_NEON)

static inline uint32
hpack_guard_bytes(uint32 bits)
{
	if (bits == 32)
		return 32;
	if (bits <= 25)
		return 7 * bits + ((4 * bits) >> 3) + 16;
	return 7 * bits + ((6 * bits) >> 3) + 16;
}

static inline uint32x4_t
neon_load4_25(const uint8 *p, uint8x16_t tbl, int32x4_t vsh, uint32x4_t vmask)
{
	uint8x16_t	raw = vld1q_u8(p);
	uint32x4_t	v = vreinterpretq_u32_u8(vqtbl1q_u8(raw, tbl));

	return vandq_u32(vshlq_u32(v, vsh), vmask);
}

static inline uint64x2_t
neon_load2_64(const uint8 *p, uint8x16_t tbl, int64x2_t vsh, uint64x2_t vmask)
{
	uint8x16_t	raw = vld1q_u8(p);
	uint64x2_t	v = vreinterpretq_u64_u8(vqtbl1q_u8(raw, tbl));

	return vandq_u64(vshlq_u64(v, vsh), vmask);
}

static inline void
neon_prep25(uint32 bits, uint8x16_t *tbl0, int32x4_t *sh0, uint8x16_t *tbl1, int32x4_t *sh1, uint32x4_t *vmask, uint32 *b4)
{
	uint8		t0[16],
				t1[16];
	int32		s0[4],
				s1[4];
	uint32		b4_off = (4 * bits) >> 3;

	for (uint32 k = 0; k < 4; k++)
	{
		uint32		bp0 = k * bits;
		uint32		bo0 = bp0 >> 3;
		uint32		bp1 = (k + 4) * bits;
		uint32		bo1 = (bp1 >> 3) - b4_off;

		s0[k] = -(int32) (bp0 & 7);
		s1[k] = -(int32) (bp1 & 7);
		for (uint32 j = 0; j < 4; j++)
		{
			t0[k * 4 + j] = (uint8) (bo0 + j);
			t1[k * 4 + j] = (uint8) (bo1 + j);
		}
	}
	*tbl0 = vld1q_u8(t0);
	*sh0 = vld1q_s32(s0);
	*tbl1 = vld1q_u8(t1);
	*sh1 = vld1q_s32(s1);
	*vmask = vdupq_n_u32((uint32) ((UINT64CONST(1) << bits) - 1));
	*b4 = b4_off;
}

static inline void
neon_prep64(uint32 bits, uint8x16_t tbl[4], int64x2_t sh[4], uint64x2_t *vmask, uint32 boff[4])
{
	for (uint32 g = 0; g < 4; g++)
		boff[g] = ((g * 2) * bits) >> 3;
	for (uint32 g = 0; g < 4; g++)
	{
		uint8		t[16];
		int64		s[2];

		for (uint32 k = 0; k < 2; k++)
		{
			uint32		bp = (g * 2 + k) * bits;
			uint32		bo = (bp >> 3) - boff[g];

			s[k] = -(int64) (bp & 7);
			for (uint32 j = 0; j < 8; j++)
				t[k * 8 + j] = (uint8) (bo + j);
		}
		tbl[g] = vld1q_u8(t);
		sh[g] = vld1q_s64(s);
	}
	*vmask = vdupq_n_u64(bits >= 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << bits) - 1);
}

static inline uint32x4_t
neon_load4_wide(const uint8 *p, uint32 bits, uint32 half, uint8x16_t tbl0, int32x4_t sh0, uint32x4_t vmask32, uint32 b4,
				const uint8x16_t tbl64[4], const int64x2_t sh64[4], uint64x2_t vmask64, const uint32 boff[4])
{
	if (bits == 32)
		return vld1q_u32((const uint32 *) (p + half * 16));
	if (bits <= 25)
		return neon_load4_25(p + (half ? b4 : 0), tbl0, sh0, vmask32);
	{
		uint64x2_t	a = neon_load2_64(p + boff[half * 2], tbl64[half * 2], sh64[half * 2], vmask64);
		uint64x2_t	b = neon_load2_64(p + boff[half * 2 + 1], tbl64[half * 2 + 1], sh64[half * 2 + 1], vmask64);

		return vuzp1q_u32(vreinterpretq_u32_u64(a), vreinterpretq_u32_u64(b));
	}
}

void
sift_cf_range_w8_neon(const uint8 *p, uint32 n, uint8 a, uint8 span, uint64 *out)
{
	const uint8x16_t va = vdupq_n_u8(a),
				vs = vdupq_n_u8(span);
	uint32		full = n / 64;

	for (uint32 w = 0; w < full; w++)
	{
		const uint8 *q = p + (size_t) w * 64;
		uint8x16_t	c0 = vcleq_u8(vsubq_u8(vld1q_u8(q + 0), va), vs);
		uint8x16_t	c1 = vcleq_u8(vsubq_u8(vld1q_u8(q + 16), va), vs);
		uint8x16_t	c2 = vcleq_u8(vsubq_u8(vld1q_u8(q + 32), va), vs);
		uint8x16_t	c3 = vcleq_u8(vsubq_u8(vld1q_u8(q + 48), va), vs);

		out[w] = sift_neon_movemask64(c0, c1, c2, c3);
	}
	if (n % 64)
	{
		uint64		m = 0;

		for (uint32 j = 0; j < n % 64; j++)
			m |= (uint64) ((uint8) (p[(size_t) full * 64 + j] - a) <= span) << j;
		out[full] = m;
	}
}

static inline uint8x16_t
neon_pack_cmp16(uint32x4_t c0, uint32x4_t c1, uint32x4_t c2, uint32x4_t c3)
{
	return sift_neon_pack16(sift_neon_pack32(c0, c1), sift_neon_pack32(c2, c3));
}

uint32
sift_cf_range_hpack_neon(const uint8 *packed, uint32 bits, uint32 n, uint32 a, uint32 span, uint64 *out)
{
	size_t		total = ((size_t) n * bits + 7) / 8;
	uint32		guard = hpack_guard_bytes(bits);
	uint8x16_t	tbl0 = {0},
				tbl1 = {0},
				tbl64[4] = {0};
	int32x4_t	sh0 = {0},
				sh1 = {0};
	int64x2_t	sh64[4] = {0};
	uint32x4_t	vmask32 = {0};
	uint64x2_t	vmask64 = {0};
	uint32		b4 = 0,
				boff[4] = {0};
	const uint32x4_t va = vdupq_n_u32(a),
				vs = vdupq_n_u32(span);
	uint32		w = 0;

	if (bits < 1 || bits > 32)
		return 0;
	if (bits <= 25)
		neon_prep25(bits, &tbl0, &sh0, &tbl1, &sh1, &vmask32, &b4);
	else if (bits != 32)
		neon_prep64(bits, tbl64, sh64, &vmask64, boff);
	for (; (w + 1) * 64 <= n; w++)
	{
		size_t		off = (size_t) w * bits * 8;
		uint8x16_t	bytes[4];

		if (off + (size_t) 7 * bits + guard > total && !(bits == 32 && off + 256 <= total))
			break;
		for (uint32 q = 0; q < 4; q++)
		{
			const uint8 *p = packed + off + (size_t) (q * 2) * bits;
			uint32x4_t	u0 = neon_load4_wide(p, bits, 0, tbl0, sh0, vmask32, b4, tbl64, sh64, vmask64, boff);
			uint32x4_t	u1 = neon_load4_wide(p, bits, 1, tbl1, sh1, vmask32, b4, tbl64, sh64, vmask64, boff);
			uint32x4_t	u2 = neon_load4_wide(p + bits, bits, 0, tbl0, sh0, vmask32, b4, tbl64, sh64, vmask64, boff);
			uint32x4_t	u3 = neon_load4_wide(p + bits, bits, 1, tbl1, sh1, vmask32, b4, tbl64, sh64, vmask64, boff);

			bytes[q] = neon_pack_cmp16(vcleq_u32(vsubq_u32(u0, va), vs), vcleq_u32(vsubq_u32(u1, va), vs),
									   vcleq_u32(vsubq_u32(u2, va), vs), vcleq_u32(vsubq_u32(u3, va), vs));
		}
		out[w] = sift_neon_movemask64(bytes[0], bytes[1], bytes[2], bytes[3]);
	}
	return w * 64;
}

uint32
sift_cf_bitmap_hpack_neon(const uint8 *packed, uint32 bits, uint32 n, const uint64 *bm, uint64 lim, uint64 *out)
{
	size_t		total = ((size_t) n * bits + 7) / 8;
	uint32		guard = hpack_guard_bytes(bits);
	uint8x16_t	tbl0 = {0},
				tbl1 = {0},
				tbl64[4] = {0};
	int32x4_t	sh0 = {0},
				sh1 = {0};
	int64x2_t	sh64[4] = {0};
	uint32x4_t	vmask32 = {0};
	uint64x2_t	vmask64 = {0};
	uint32		b4 = 0,
				boff[4] = {0};
	uint32		w = 0;

	if (bits < 1 || bits > 32)
		return 0;
	if (bits <= 25)
		neon_prep25(bits, &tbl0, &sh0, &tbl1, &sh1, &vmask32, &b4);
	else if (bits != 32)
		neon_prep64(bits, tbl64, sh64, &vmask64, boff);
	for (; (w + 1) * 64 <= n; w++)
	{
		size_t		off = (size_t) w * bits * 8;
		uint64		m = 0;

		if (off + (size_t) 7 * bits + guard > total && !(bits == 32 && off + 256 <= total))
			break;
		for (uint32 g = 0; g < 8; g++)
		{
			const uint8 *p = packed + off + (size_t) g * bits;
			uint32x4_t	u0 = neon_load4_wide(p, bits, 0, tbl0, sh0, vmask32, b4, tbl64, sh64, vmask64, boff);
			uint32x4_t	u1 = neon_load4_wide(p, bits, 1, tbl1, sh1, vmask32, b4, tbl64, sh64, vmask64, boff);
			uint32		lanes[8];

			vst1q_u32(lanes + 0, u0);
			vst1q_u32(lanes + 4, u1);
			for (uint32 j = 0; j < 8; j++)
				if (lanes[j] <= lim && ((bm[lanes[j] >> 6] >> (lanes[j] & 63)) & 1))
					m |= UINT64CONST(1) << (g * 8 + j);
		}
		out[w] = m;
	}
	return w * 64;
}

uint32
sift_cf_set_hpack_neon(const uint8 *packed, uint32 bits, uint32 n, const uint32 *vals, uint32 nset, uint64 *out)
{
	size_t		total = ((size_t) n * bits + 7) / 8;
	uint32		guard = hpack_guard_bytes(bits);
	uint8x16_t	tbl0 = {0},
				tbl1 = {0},
				tbl64[4] = {0};
	int32x4_t	sh0 = {0},
				sh1 = {0};
	int64x2_t	sh64[4] = {0};
	uint32x4_t	vmask32 = {0},
				vkeys[16];
	uint64x2_t	vmask64 = {0};
	uint32		b4 = 0,
				boff[4] = {0},
				w = 0;

	if (bits < 1 || bits > 32 || nset == 0 || nset > 16)
		return 0;
	for (uint32 k = 0; k < nset; k++)
		vkeys[k] = vdupq_n_u32(vals[k]);
	if (bits <= 25)
		neon_prep25(bits, &tbl0, &sh0, &tbl1, &sh1, &vmask32, &b4);
	else if (bits != 32)
		neon_prep64(bits, tbl64, sh64, &vmask64, boff);
	for (; (w + 1) * 64 <= n; w++)
	{
		size_t		off = (size_t) w * bits * 8;
		uint8x16_t	bytes[4];

		if (off + (size_t) 7 * bits + guard > total && !(bits == 32 && off + 256 <= total))
			break;
		for (uint32 q = 0; q < 4; q++)
		{
			const uint8 *p = packed + off + (size_t) (q * 2) * bits;
			uint32x4_t	u[4] = {
				neon_load4_wide(p, bits, 0, tbl0, sh0, vmask32, b4, tbl64, sh64, vmask64, boff),
				neon_load4_wide(p, bits, 1, tbl1, sh1, vmask32, b4, tbl64, sh64, vmask64, boff),
				neon_load4_wide(p + bits, bits, 0, tbl0, sh0, vmask32, b4, tbl64, sh64, vmask64, boff),
				neon_load4_wide(p + bits, bits, 1, tbl1, sh1, vmask32, b4, tbl64, sh64, vmask64, boff)
			};
			uint32x4_t	c[4];

			for (int i = 0; i < 4; i++)
			{
				uint32x4_t	acc = vceqq_u32(u[i], vkeys[0]);

				for (uint32 k = 1; k < nset; k++)
					acc = vorrq_u32(acc, vceqq_u32(u[i], vkeys[k]));
				c[i] = acc;
			}
			bytes[q] = neon_pack_cmp16(c[0], c[1], c[2], c[3]);
		}
		out[w] = sift_neon_movemask64(bytes[0], bytes[1], bytes[2], bytes[3]);
	}
	return w * 64;
}

static inline uint64x2_t
neon_prefix2(uint64x2_t d, uint64 *v_run)
{
	uint64x2_t	z = vdupq_n_u64(0);
	uint64x2_t	p = vaddq_u64(d, vextq_u64(z, d, 1));
	uint64x2_t	res = vaddq_u64(vdupq_n_u64(*v_run), p);

	*v_run = vgetq_lane_u64(res, 1);
	return res;
}

uint32
sift_cf_delta_range_neon(const uint8 *packed, uint32 bits, uint32 nd, bool monotone, bool invert_res, int64 lo, uint64 span, uint64 *v_io, uint64 *out, bool *stopped)
{
	size_t		total = ((size_t) nd * bits + 7) / 8;
	uint32		guard = hpack_guard_bytes(bits);
	uint8x16_t	tbl0 = {0},
				tbl1 = {0},
				tbl64[4] = {0};
	int32x4_t	sh0 = {0},
				sh1 = {0};
	int64x2_t	sh64[4] = {0};
	uint32x4_t	vmask32 = {0};
	uint64x2_t	vmask64 = {0};
	uint32		b4 = 0,
				boff[4] = {0},
				w = 0;
	int64		hi = (int64) ((uint64) lo + span);
	uint64		v_run = *v_io;
	const uint64x2_t vlo = vdupq_n_u64((uint64) lo),
				vspan = vdupq_n_u64(span),
				vone = vdupq_n_u64(1);
	const int64x2_t vhi = vdupq_n_s64(hi);

	*stopped = false;
	if (bits < 1 || bits > 32)
		return 0;
	if (bits <= 25)
		neon_prep25(bits, &tbl0, &sh0, &tbl1, &sh1, &vmask32, &b4);
	else if (bits != 32)
		neon_prep64(bits, tbl64, sh64, &vmask64, boff);
	for (; (w + 1) * 64 <= nd; w++)
	{
		size_t		off = (size_t) w * bits * 8;
		uint64		m = 0;

		if (off + (size_t) 7 * bits + guard > total && !(bits == 32 && off + 256 <= total))
			break;
		for (uint32 g = 0; g < 8; g++)
		{
			const uint8 *p = packed + off + (size_t) g * bits;
			uint64x2_t	d[4];
			uint64		saved = v_run;

			if (bits <= 25 || bits == 32)
			{
				uint32x4_t	u0 = bits == 32 ? vld1q_u32((const uint32 *) p) : neon_load4_25(p, tbl0, sh0, vmask32);
				uint32x4_t	u1 = bits == 32 ? vld1q_u32((const uint32 *) (p + 16)) : neon_load4_25(p + b4, tbl1, sh1, vmask32);

				d[0] = vmovl_u32(vget_low_u32(u0));
				d[1] = vmovl_u32(vget_high_u32(u0));
				d[2] = vmovl_u32(vget_low_u32(u1));
				d[3] = vmovl_u32(vget_high_u32(u1));
			}
			else
				for (int q = 0; q < 4; q++)
					d[q] = neon_load2_64(p + boff[q], tbl64[q], sh64[q], vmask64);
			for (int q = 0; q < 4; q++)
			{
				if (!monotone)
					d[q] = veorq_u64(vshrq_n_u64(d[q], 1), vreinterpretq_u64_s64(vnegq_s64(vreinterpretq_s64_u64(vandq_u64(d[q], vone)))));
				d[q] = neon_prefix2(d[q], &v_run);
			}
			if (monotone && !invert_res)
			{
				uint64x2_t	over = vorrq_u64(vorrq_u64(vcgtq_s64(vreinterpretq_s64_u64(d[0]), vhi), vcgtq_s64(vreinterpretq_s64_u64(d[1]), vhi)),
											 vorrq_u64(vcgtq_s64(vreinterpretq_s64_u64(d[2]), vhi), vcgtq_s64(vreinterpretq_s64_u64(d[3]), vhi)));

				if (vmaxvq_u32(vreinterpretq_u32_u64(over)) != 0)
				{
					out[w] |= m << 1;
					out[w + 1] |= m >> 63;
					*v_io = saved;
					return w * 64 + g * 8;
				}
			}
			for (int q = 0; q < 4; q++)
			{
				uint64x2_t	c = vcleq_u64(vsubq_u64(d[q], vlo), vspan);
				uint32		b0 = (vgetq_lane_u64(c, 0) & 1) ^ (uint32) invert_res;
				uint32		b1 = (vgetq_lane_u64(c, 1) & 1) ^ (uint32) invert_res;

				m |= (uint64) (b0 | (b1 << 1)) << (g * 8 + q * 2);
			}
		}
		out[w] |= m << 1;
		out[w + 1] |= m >> 63;
	}
	*v_io = v_run;
	return w * 64;
}

uint32
sift_cf_delta_set_neon(const uint8 *packed, uint32 bits, uint32 nd, bool monotone, bool invert_res, const int64 *vals, uint32 nset, uint64 *v_io, uint64 *out)
{
	size_t		total = ((size_t) nd * bits + 7) / 8;
	uint32		guard = hpack_guard_bytes(bits);
	uint8x16_t	tbl0 = {0},
				tbl1 = {0},
				tbl64[4] = {0};
	int32x4_t	sh0 = {0},
				sh1 = {0};
	int64x2_t	sh64[4] = {0};
	uint32x4_t	vmask32 = {0};
	uint64x2_t	vmask64 = {0},
				vkeys[16];
	uint32		b4 = 0,
				boff[4] = {0},
				w = 0;
	uint64		v_run = *v_io;
	const uint64x2_t vone = vdupq_n_u64(1);

	if (bits < 1 || bits > 32 || nset == 0 || nset > 16)
		return 0;
	for (uint32 k = 0; k < nset; k++)
		vkeys[k] = vdupq_n_u64((uint64) vals[k]);
	if (bits <= 25)
		neon_prep25(bits, &tbl0, &sh0, &tbl1, &sh1, &vmask32, &b4);
	else if (bits != 32)
		neon_prep64(bits, tbl64, sh64, &vmask64, boff);
	for (; (w + 1) * 64 <= nd; w++)
	{
		size_t		off = (size_t) w * bits * 8;
		uint64		m = 0;

		if (off + (size_t) 7 * bits + guard > total && !(bits == 32 && off + 256 <= total))
			break;
		for (uint32 g = 0; g < 8; g++)
		{
			const uint8 *p = packed + off + (size_t) g * bits;
			uint64x2_t	d[4];

			if (bits <= 25 || bits == 32)
			{
				uint32x4_t	u0 = bits == 32 ? vld1q_u32((const uint32 *) p) : neon_load4_25(p, tbl0, sh0, vmask32);
				uint32x4_t	u1 = bits == 32 ? vld1q_u32((const uint32 *) (p + 16)) : neon_load4_25(p + b4, tbl1, sh1, vmask32);

				d[0] = vmovl_u32(vget_low_u32(u0));
				d[1] = vmovl_u32(vget_high_u32(u0));
				d[2] = vmovl_u32(vget_low_u32(u1));
				d[3] = vmovl_u32(vget_high_u32(u1));
			}
			else
				for (int q = 0; q < 4; q++)
					d[q] = neon_load2_64(p + boff[q], tbl64[q], sh64[q], vmask64);
			for (int q = 0; q < 4; q++)
			{
				uint64x2_t	acc;

				if (!monotone)
					d[q] = veorq_u64(vshrq_n_u64(d[q], 1), vreinterpretq_u64_s64(vnegq_s64(vreinterpretq_s64_u64(vandq_u64(d[q], vone)))));
				d[q] = neon_prefix2(d[q], &v_run);
				acc = vceqq_u64(d[q], vkeys[0]);
				for (uint32 k = 1; k < nset; k++)
					acc = vorrq_u64(acc, vceqq_u64(d[q], vkeys[k]));
				{
					uint32		b0 = (vgetq_lane_u64(acc, 0) & 1) ^ (uint32) invert_res;
					uint32		b1 = (vgetq_lane_u64(acc, 1) & 1) ^ (uint32) invert_res;

					m |= (uint64) (b0 | (b1 << 1)) << (g * 8 + q * 2);
				}
			}
		}
		out[w] |= m << 1;
		out[w + 1] |= m >> 63;
	}
	*v_io = v_run;
	return w * 64;
}

#endif
