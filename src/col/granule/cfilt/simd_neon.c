/*
 * col/granule/cfilt/simd_neon.c - NEON kernels for horizontal bitpacked range, set and dict filters (col/granule/cfilt/simd.h).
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

/* The state of the 4-value loads of a horizontally packed array: the tables and shifts of its width and the bytes it holds */
typedef struct NeonLoad
{
	uint8x16_t	tbl0,
				tbl1,
				tbl64[4];
	int32x4_t	sh0,
				sh1;
	int64x2_t	sh64[4];
	uint32x4_t	vmask32;
	uint64x2_t	vmask64;
	uint32		bits,
				b4,
				boff[4],
				guard;
	size_t		total;
} NeonLoad;

static inline void
neon_load_init(NeonLoad *l, uint32 bits, uint32 n)
{
	*l = (NeonLoad) {.bits = bits,.guard = hpack_guard_bytes(bits),.total = ((size_t) n * bits + 7) / 8};
	if (bits <= 25)
		neon_prep25(bits, &l->tbl0, &l->sh0, &l->tbl1, &l->sh1, &l->vmask32, &l->b4);
	else if (bits != 32)
		neon_prep64(bits, l->tbl64, l->sh64, &l->vmask64, l->boff);
}

/* Word w (values 64w to 64w + 63) is read without a load past the packed bytes */
static inline bool
neon_word_fits(const NeonLoad *l, uint32 w)
{
	size_t		off = (size_t) w * l->bits * 8;

	return off + (size_t) 7 * l->bits + l->guard <= l->total || (l->bits == 32 && off + 256 <= l->total);
}

/* Values half * 4 to half * 4 + 3 of the 8 that start at p */
static inline uint32x4_t
neon_load4(const NeonLoad *l, const uint8 *p, uint32 half)
{
	return neon_load4_wide(p, l->bits, half, half ? l->tbl1 : l->tbl0, half ? l->sh1 : l->sh0, l->vmask32, l->b4, l->tbl64, l->sh64, l->vmask64, l->boff);
}

static inline uint8x16_t
neon_pack_cmp16(uint32x4_t c0, uint32x4_t c1, uint32x4_t c2, uint32x4_t c3)
{
	return sift_neon_pack16(sift_neon_pack32(c0, c1), sift_neon_pack32(c2, c3));
}

uint32
sift_cf_range_hpack_neon(const uint8 *packed, uint32 bits, uint32 n, uint32 a, uint32 span, uint64 *out)
{
	NeonLoad	l;
	const uint32x4_t va = vdupq_n_u32(a),
				vs = vdupq_n_u32(span);
	uint32		w = 0;

	if (bits < 1 || bits > 32)
		return 0;
	neon_load_init(&l, bits, n);
	for (; (w + 1) * 64 <= n && neon_word_fits(&l, w); w++)
	{
		const uint8 *word = packed + (size_t) w * bits * 8;
		uint8x16_t	bytes[4];

		for (uint32 q = 0; q < 4; q++)
		{
			const uint8 *p = word + (size_t) (q * 2) * bits;
			uint32x4_t	u0 = neon_load4(&l, p, 0);
			uint32x4_t	u1 = neon_load4(&l, p, 1);
			uint32x4_t	u2 = neon_load4(&l, p + bits, 0);
			uint32x4_t	u3 = neon_load4(&l, p + bits, 1);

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
	NeonLoad	l;
	uint32		w = 0;

	if (bits < 1 || bits > 32)
		return 0;
	neon_load_init(&l, bits, n);
	for (; (w + 1) * 64 <= n && neon_word_fits(&l, w); w++)
	{
		const uint8 *word = packed + (size_t) w * bits * 8;
		uint64		m = 0;

		for (uint32 g = 0; g < 8; g++)
		{
			const uint8 *p = word + (size_t) g * bits;
			uint32x4_t	u0 = neon_load4(&l, p, 0);
			uint32x4_t	u1 = neon_load4(&l, p, 1);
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
	NeonLoad	l;
	uint32x4_t	vkeys[16];
	uint32		w = 0;

	if (bits < 1 || bits > 32 || nset == 0 || nset > 16)
		return 0;
	for (uint32 k = 0; k < nset; k++)
		vkeys[k] = vdupq_n_u32(vals[k]);
	neon_load_init(&l, bits, n);
	for (; (w + 1) * 64 <= n && neon_word_fits(&l, w); w++)
	{
		const uint8 *word = packed + (size_t) w * bits * 8;
		uint8x16_t	bytes[4];

		for (uint32 q = 0; q < 4; q++)
		{
			const uint8 *p = word + (size_t) (q * 2) * bits;
			uint32x4_t	u[4] = {
				neon_load4(&l, p, 0),
				neon_load4(&l, p, 1),
				neon_load4(&l, p + bits, 0),
				neon_load4(&l, p + bits, 1)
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

/* ---- fused vertical 32-lane bitpacked set and bitmap kernels ---- */

static inline uint32x4_t
vblock_load4_neon(const uint8 *a, const uint8 *b, uint32 g, bool cross, int32x4_t vsh, int32x4_t vrsh, uint32x4_t vmask)
{
	uint32x4_t	x = vld1q_u32((const uint32 *) (a + g * 16));

	x = vshlq_u32(x, vsh);
	if (cross)
	{
		uint32x4_t	y = vld1q_u32((const uint32 *) (b + g * 16));

		x = vorrq_u32(x, vshlq_u32(y, vrsh));
	}
	return vandq_u32(x, vmask);
}

void
sift_cf_vblock_set_neon(const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset, uint64 *out)
{
	uint32x4_t	vkeys[16];
	const uint32x4_t vmask = vdupq_n_u32(W >= 32 ? ~0u : (1u << W) - 1);
	const uint8x16_t z = vdupq_n_u8(0);

	for (uint32 k = 0; k < nset; k++)
		vkeys[k] = vdupq_n_u32(vals[k]);
	for (uint32 r = 0; r < rows; r++)
	{
		uint32		bp = r * W;
		uint32		sh = bp & 31;
		bool		cross = sh + W > 32;
		const uint8 *a = src + (size_t) (bp >> 5) * 128;
		const uint8 *b = a + 128;
		int32x4_t	vsh = vdupq_n_s32(-(int32) sh);
		int32x4_t	vrsh = vdupq_n_s32((int32) (32 - sh));
		uint32x4_t	c[8];
		uint32		rmask;

		for (uint32 g = 0; g < 8; g++)
		{
			uint32x4_t	u = vblock_load4_neon(a, b, g, cross, vsh, vrsh, vmask);
			uint32x4_t	acc = vceqq_u32(u, vkeys[0]);

			for (uint32 k = 1; k < nset; k++)
				acc = vorrq_u32(acc, vceqq_u32(u, vkeys[k]));
			c[g] = acc;
		}
		rmask = (uint32) sift_neon_movemask64(neon_pack_cmp16(c[0], c[1], c[2], c[3]),
											  neon_pack_cmp16(c[4], c[5], c[6], c[7]), z, z);
		if ((r & 1) == 0)
			out[r >> 1] = (uint64) rmask;
		else
			out[r >> 1] |= (uint64) rmask << 32;
	}
}

void
sift_cf_vblock_bitmap_neon(const uint8 *src, uint32 W, uint32 rows, const uint64 *bm, uint64 lim, uint64 *out)
{
	const uint32x4_t vmask = vdupq_n_u32(W >= 32 ? ~0u : (1u << W) - 1);
	const uint8x16_t z = vdupq_n_u8(0);
	const bool	small = lim < 32;
	const uint32x4_t vlim = vdupq_n_u32(small ? (uint32) lim : 0);
	const uint32x4_t vbm0 = vdupq_n_u32(small ? (uint32) bm[0] : 0);
	const uint32x4_t v1 = vdupq_n_u32(1);

	for (uint32 r = 0; r < rows; r++)
	{
		uint32		bp = r * W;
		uint32		sh = bp & 31;
		bool		cross = sh + W > 32;
		const uint8 *a = src + (size_t) (bp >> 5) * 128;
		const uint8 *b = a + 128;
		int32x4_t	vsh = vdupq_n_s32(-(int32) sh);
		int32x4_t	vrsh = vdupq_n_s32((int32) (32 - sh));
		uint32		rmask = 0;

		if (small)
		{
			uint32x4_t	c[8];

			for (uint32 g = 0; g < 8; g++)
			{
				uint32x4_t	u = vblock_load4_neon(a, b, g, cross, vsh, vrsh, vmask);
				uint32x4_t	in_rng = vcleq_u32(u, vlim);
				uint32x4_t	bit = vandq_u32(vshlq_u32(vbm0, vnegq_s32(vreinterpretq_s32_u32(u))), v1);

				c[g] = vandq_u32(in_rng, vceqq_u32(bit, v1));
			}
			rmask = (uint32) sift_neon_movemask64(neon_pack_cmp16(c[0], c[1], c[2], c[3]),
												  neon_pack_cmp16(c[4], c[5], c[6], c[7]), z, z);
		}
		else
			for (uint32 g = 0; g < 8; g++)
			{
				uint32x4_t	u = vblock_load4_neon(a, b, g, cross, vsh, vrsh, vmask);
				uint32		lanes[4];

				vst1q_u32(lanes, u);
				for (uint32 j = 0; j < 4; j++)
					if (lanes[j] <= lim && ((bm[lanes[j] >> 6] >> (lanes[j] & 63)) & 1))
						rmask |= 1u << (g * 4 + j);
			}
		if ((r & 1) == 0)
			out[r >> 1] = (uint64) rmask;
		else
			out[r >> 1] |= (uint64) rmask << 32;
	}
}

#endif
