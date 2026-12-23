/*
 * col/f2/preagg/v2_soa_codec.c - Per-stream vector codecs for PAG2 v8 SoA blocks
 * (const, RLE, FOR+bitpack, delta+FOR+bitpack, min-width+exceptions, presence bitmaps).
 */
/* check-memory: allow-allocs bounded scratch buffers for per-block vector encoding */
#include "core/host.h"

#include "col/codec/codec.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/preagg/v2_soa_int.h"
#include "core/bounds.h"
#include "core/cpu.h"
#include "core/simd_kern.h"
#include "core/span.h"
#include "core/varint.h"

#if defined(__x86_64__)
#include <immintrin.h>
#elif defined(SIFT_HAVE_NEON)
#include <arm_neon.h>
#endif

static inline uint8
bits_needed_u64(uint64 v)
{
	if (v == 0)
		return 0;
	return (uint8) (64 - __builtin_clzll(v));
}

static inline uint32
varint_len_u64(uint64 v)
{
	uint8		buf[10];

	return (uint32) (sift_put_varint(buf, v) - buf);
}

#if defined(__x86_64__) || defined(SIFT_HAVE_NEON)
static inline void
bp_pack_fixed_tail(const uint64 *vals, uint32 i, uint32 n, uint8 bw, uint8 *dst)
{
	if (bw == 8)
		for (; i < n; i++)
			dst[i] = (uint8) vals[i];
	else if (bw == 16)
		for (; i < n; i++)
		{
			uint16		v16 = (uint16) vals[i];

			memcpy(dst + (size_t) i * 2u, &v16, sizeof(v16));
		}
	else
		for (; i < n; i++)
		{
			uint32		v32 = (uint32) vals[i];

			memcpy(dst + (size_t) i * 4u, &v32, sizeof(v32));
		}
}
#endif

#if defined(__x86_64__)
static inline SIFT_TARGET_AVX2 __m128i
load4_u64_to_u32_avx2(const uint64 *p)
{
	return _mm256_castsi256_si128(_mm256_permute4x64_epi64(
		_mm256_shuffle_epi32(_mm256_loadu_si256((const __m256i *) p), 0x08), 0xD8));
}

static SIFT_TARGET_AVX2 void
bp_pack_fixed_avx2(const uint64 *vals, uint32 n, uint8 bw, uint8 *dst)
{
	uint32		i = 0;

	if (bw == 8)
	{
		const __m128i m16 = _mm_set1_epi32(0x0000FFFF);
		const __m128i m8 = _mm_set1_epi16(0x00FF);

		for (; i + 16u <= n; i += 16u)
		{
			const __m128i w0 = _mm_and_si128(_mm_packus_epi32(_mm_and_si128(load4_u64_to_u32_avx2(vals + i), m16),
															  _mm_and_si128(load4_u64_to_u32_avx2(vals + i + 4), m16)), m8);
			const __m128i w1 = _mm_and_si128(_mm_packus_epi32(_mm_and_si128(load4_u64_to_u32_avx2(vals + i + 8), m16),
															  _mm_and_si128(load4_u64_to_u32_avx2(vals + i + 12), m16)), m8);

			_mm_storeu_si128((__m128i *) (dst + i), _mm_packus_epi16(w0, w1));
		}
	}
	else if (bw == 16)
	{
		const __m128i m16 = _mm_set1_epi32(0x0000FFFF);

		for (; i + 8u <= n; i += 8u)
			_mm_storeu_si128((__m128i *) (dst + (size_t) i * 2u),
							 _mm_packus_epi32(_mm_and_si128(load4_u64_to_u32_avx2(vals + i), m16),
											  _mm_and_si128(load4_u64_to_u32_avx2(vals + i + 4), m16)));
	}
	else
	{
		for (; i + 4u <= n; i += 4u)
			_mm_storeu_si128((__m128i *) (dst + (size_t) i * 4u), load4_u64_to_u32_avx2(vals + i));
	}
	bp_pack_fixed_tail(vals, i, n, bw, dst);
}

static SIFT_TARGET_AVX2 uint32
flags_to_bits_avx2(const uint8 *flags, uint32 n, uint8 *dst)
{
	const __m256i zero = _mm256_setzero_si256();
	uint32		i = 0;

	for (; i + 32u <= n; i += 32u)
	{
		const uint32 bits = ~(uint32) _mm256_movemask_epi8(
			_mm256_cmpeq_epi8(_mm256_loadu_si256((const __m256i *) (flags + i)), zero));

		memcpy(dst + (i >> 3), &bits, sizeof(bits));
	}
	return i;
}
#elif defined(SIFT_HAVE_NEON)
static inline uint32x4_t
load4_u64_to_u32_neon(const uint64 *p)
{
	return vuzp1q_u32(vreinterpretq_u32_u64(vld1q_u64(p)), vreinterpretq_u32_u64(vld1q_u64(p + 2)));
}

static void
bp_pack_fixed_neon(const uint64 *vals, uint32 n, uint8 bw, uint8 *dst)
{
	uint32		i = 0;

	if (bw == 8)
	{
		for (; i + 16u <= n; i += 16u)
		{
			const uint16x8_t w0 = vmovn_high_u32(vmovn_u32(load4_u64_to_u32_neon(vals + i)), load4_u64_to_u32_neon(vals + i + 4));
			const uint16x8_t w1 = vmovn_high_u32(vmovn_u32(load4_u64_to_u32_neon(vals + i + 8)), load4_u64_to_u32_neon(vals + i + 12));

			vst1q_u8(dst + i, vmovn_high_u16(vmovn_u16(w0), w1));
		}
	}
	else if (bw == 16)
	{
		for (; i + 8u <= n; i += 8u)
			vst1q_u8(dst + (size_t) i * 2u,
					 vreinterpretq_u8_u16(vmovn_high_u32(vmovn_u32(load4_u64_to_u32_neon(vals + i)),
														 load4_u64_to_u32_neon(vals + i + 4))));
	}
	else
	{
		for (; i + 4u <= n; i += 4u)
			vst1q_u8(dst + (size_t) i * 4u, vreinterpretq_u8_u32(load4_u64_to_u32_neon(vals + i)));
	}
	bp_pack_fixed_tail(vals, i, n, bw, dst);
}

static uint32
flags_to_bits_neon(const uint8 *flags, uint32 n, uint8 *dst)
{
	static const uint8 w_arr[8] = {1, 2, 4, 8, 16, 32, 64, 128};
	const uint8x8_t w = vld1_u8(w_arr);
	uint32		i = 0;

	for (; i + 16u <= n; i += 16u)
	{
		const uint8x16_t nz = vtstq_u8(vld1q_u8(flags + i), vld1q_u8(flags + i));

		dst[i >> 3] = vaddv_u8(vand_u8(vget_low_u8(nz), w));
		dst[(i >> 3) + 1u] = vaddv_u8(vand_u8(vget_high_u8(nz), w));
	}
	return i;
}
#endif

static void
bp_encode(const uint64 *vals, uint32 n, uint8 bw, SiftPartBuf *out)
{
	uint64		nbytes;
	uint64		base;
	uint8	   *dst;

	if (bw == 0 || n == 0)
		return;
	if (bw == 64)
	{
		sift_part_buf_append(out, vals, (uint64) n * sizeof(uint64));
		return;
	}
	nbytes = ((uint64) n * bw + 7u) >> 3;
	base = out->len;
	sift_part_buf_reserve(out, base + nbytes);
	dst = (uint8 *) out->data + base;
	if (bw == 8 || bw == 16 || bw == 32)
	{
#if defined(__x86_64__)
		if (sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
		{
			bp_pack_fixed_avx2(vals, n, bw, dst);
			out->len = base + nbytes;
			return;
		}
#elif defined(SIFT_HAVE_NEON)
		if (sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
		{
			bp_pack_fixed_neon(vals, n, bw, dst);
			out->len = base + nbytes;
			return;
		}
#endif
		if (bw == 8)
			for (uint32 i = 0; i < n; i++)
				dst[i] = (uint8) vals[i];
		else if (bw == 16)
			for (uint32 i = 0; i < n; i++)
			{
				uint16		v16 = (uint16) vals[i];

				memcpy(dst + (size_t) i * 2u, &v16, sizeof(v16));
			}
		else
			for (uint32 i = 0; i < n; i++)
			{
				uint32		v32 = (uint32) vals[i];

				memcpy(dst + (size_t) i * 4u, &v32, sizeof(v32));
			}
		out->len = base + nbytes;
		return;
	}
	{
		const uint64 mask = (UINT64_C(1) << bw) - 1u;
		uint64		acc = 0;
		uint32		bits = 0;
		uint64		out_pos = 0;

		for (uint32 i = 0; i < n; i++)
		{
			const uint64 v = vals[i] & mask;

			acc |= v << bits;
			bits += bw;
			if (bits >= 64u)
			{
				memcpy(dst + out_pos, &acc, sizeof(acc));
				out_pos += 8u;
				bits -= 64u;
				acc = bits > 0 ? (v >> (bw - bits)) : 0;
			}
		}
		if (bits > 0)
			memcpy(dst + out_pos, &acc, (size_t) ((bits + 7u) >> 3));
	}
	out->len = base + nbytes;
}

static inline uint64
unpack_bits_tail(const uint8 *src, uint64 bitpos, uint32 bw)
{
	uint64		v = 0;
	uint64		byte_i = bitpos >> 3;
	uint32		bit_off = (uint32) (bitpos & 7u);
	uint32		rem = bw;
	uint32		shift = 0;

	while (rem > 0)
	{
		const uint32 take = Min(rem, 8u - bit_off);
		const uint64 chunk = (src[byte_i] >> bit_off) & ((1u << take) - 1u);

		v |= chunk << shift;
		shift += take;
		rem -= take;
		byte_i++;
		bit_off = 0;
	}
	return v;
}

static bool
bp_decode_for(SiftSpan *sp, uint32 n, uint8 bw, uint64 base, uint64 *out)
{
	uint64		nbytes;
	const uint8 *src;
	uint64		bitpos = 0;
	uint64		mask;
	uint32		i = 0;

	if (bw > 64)
		return false;
	if (bw == 0)
	{
		if (base == 0)
		{
			if (n > 0)
				memset(out, 0, (size_t) n * sizeof(uint64));
		}
		else
		{
			for (; i < n; i++)
				out[i] = base;
		}
		return true;
	}
	if (bw == 64)
	{
		if (!sift_span_try_read_bytes(sp, out, (size_t) n * sizeof(uint64)))
			return false;
		if (base != 0)
			sift_cck->for_i64[SIFT_COLW_64](out, n, (int64) base, (int64 *) out);
		return true;
	}
	nbytes = ((uint64) n * bw + 7u) >> 3;
	if (nbytes > sp->len)
		return false;
	src = sp->ptr;
	if (bw == 8)
		sift_cck->for_i64[SIFT_COLW_8](src, n, (int64) base, (int64 *) out);
	else if (bw == 16)
		sift_cck->for_i64[SIFT_COLW_16](src, n, (int64) base, (int64 *) out);
	else if (bw == 32)
		sift_cck->for_i64[SIFT_COLW_32](src, n, (int64) base, (int64 *) out);
	else
	{
		uint32		tail_start;

		if (bw < 32 && nbytes >= SIFT_COL_PAD)
		{
			uint32		tmp[256];

			while (i + 8u <= n)
			{
				const uint64 byte_off = bitpos >> 3;
				uint32		chunk = Min(n - i, 256u) & ~7u;

				while (chunk >= 8u && byte_off + (((uint64) chunk * bw) >> 3) + SIFT_COL_PAD > nbytes)
					chunk = (chunk >> 1) & ~7u;
				if (chunk < 8u)
					break;
				sift_colk->unpack(src + byte_off, bw, chunk, tmp);
				sift_cck->for_i64[SIFT_COLW_32](tmp, chunk, (int64) base, (int64 *) (out + i));
				i += chunk;
				bitpos += (uint64) chunk * bw;
			}
		}
		tail_start = i;
		mask = (UINT64_C(1) << bw) - 1u;
		if (bw <= 56 && nbytes >= sizeof(uint64))
		{
			const uint64 safe_bytes = nbytes - sizeof(uint64);

			for (; i < n && (bitpos >> 3) <= safe_bytes; i++, bitpos += bw)
			{
				uint64		w;

				memcpy(&w, src + (bitpos >> 3), sizeof(w));
				out[i] = (w >> (bitpos & 7u)) & mask;
			}
		}
		for (; i < n; i++, bitpos += bw)
			out[i] = unpack_bits_tail(src, bitpos, bw);
		if (base != 0 && tail_start < n)
			sift_cck->for_i64[SIFT_COLW_64](out + tail_start, n - tail_start, (int64) base, (int64 *) (out + tail_start));
	}
	sp->ptr += nbytes;
	sp->len -= (size_t) nbytes;
	return true;
}

static bool
bp_decode_delta_for(SiftSpan *sp, uint32 n, uint8 bw, uint64 first, uint64 dmin_u, uint64 *out)
{
	out[0] = first;
	if (n <= 1u)
		return true;
	if (bw <= 32)
	{
		const uint32 m = n - 1u;
		const uint64 nbytes = ((uint64) m * bw + 7u) >> 3;
		const uint8 *src;
		uint32		tmp[257];
		uint32		pos = 0;
		uint64		bitpos = 0;
		const uint64 mask = bw == 32 ? UINT32_MAX : ((UINT64_C(1) << bw) - 1u);

		if (nbytes > sp->len)
			return false;
		src = sp->ptr;
		tmp[0] = 0;
		while (pos < m)
		{
			const uint32 chunk = Min(m - pos, 256u);

			if (bw == 0)
				memset(tmp + 1, 0, (size_t) chunk * sizeof(uint32));
			else if (bw == 8)
				for (uint32 k = 0; k < chunk; k++)
					tmp[k + 1] = src[pos + k];
			else if (bw == 16)
				for (uint32 k = 0; k < chunk; k++)
				{
					uint16		v16;

					memcpy(&v16, src + (size_t) (pos + k) * 2u, 2u);
					tmp[k + 1] = v16;
				}
			else if (bw == 32)
				memcpy(tmp + 1, src + (size_t) pos * 4u, (size_t) chunk * sizeof(uint32));
			else if ((chunk & 7u) == 0 && (bitpos & 7u) == 0 &&
					 (bitpos >> 3) + (((uint64) chunk * bw) >> 3) + SIFT_COL_PAD <= nbytes)
			{
				sift_colk->unpack(src + (bitpos >> 3), bw, chunk, tmp + 1);
				bitpos += (uint64) chunk * bw;
			}
			else
			{
				const uint64 safe_bytes = nbytes >= sizeof(uint64) ? nbytes - sizeof(uint64) : 0;
				uint32		k = 0;

				if (nbytes >= sizeof(uint64))
					for (; k < chunk && (bitpos >> 3) <= safe_bytes; k++, bitpos += bw)
					{
						uint64		w;

						memcpy(&w, src + (bitpos >> 3), sizeof(w));
						tmp[k + 1] = (uint32) ((w >> (bitpos & 7u)) & mask);
					}
				for (; k < chunk; k++, bitpos += bw)
					tmp[k + 1] = (uint32) unpack_bits_tail(src, bitpos, bw);
			}
			sift_cck->prefix64(tmp, chunk + 1u, (int64 *) (out + pos), (int64) out[pos], (int64) dmin_u);
			pos += chunk;
		}
		sp->ptr += nbytes;
		sp->len -= (size_t) nbytes;
		return true;
	}
	if (!bp_decode_for(sp, n - 1u, bw, 0, out + 1))
		return false;
	for (uint32 i = 1; i < n; i++)
		out[i] = out[i - 1u] + dmin_u + out[i];
	return true;
}

bool
sift_soa_vec_equal_u64(const uint64 *a, const uint64 *b, uint32 n)
{
	return n == 0 || memcmp(a, b, (size_t) n * sizeof(uint64)) == 0;
}

void
sift_soa_put_bitmap(const uint8 *flags, uint32 n, SiftPartBuf *out)
{
	const uint64 nbytes = ((uint64) n + 7u) >> 3;
	const uint64 base = out->len;
	uint8	   *dst;
	uint32		i = 0;

	if (nbytes == 0)
		return;
	sift_part_buf_reserve(out, base + nbytes);
	dst = (uint8 *) out->data + base;
#if defined(__x86_64__)
	if (n >= 32u && sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
		i = flags_to_bits_avx2(flags, n, dst);
#elif defined(SIFT_HAVE_NEON)
	if (n >= 16u && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
		i = flags_to_bits_neon(flags, n, dst);
#endif
	if (i < n)
		memset(dst + (i >> 3), 0, (size_t) (nbytes - (i >> 3)));
	for (; i < n; i++)
		if (flags[i] != 0)
			dst[i >> 3] |= (uint8) (1u << (i & 7u));
	out->len = base + nbytes;
}

static bool
soa_get_bitmap_counted(SiftSpan *sp, uint32 n, uint8 *flags, uint32 *np_out)
{
	const uint64 nbytes = ((uint64) n + 7u) >> 3;
	const uint8 *src;
	const uint32 n_vec = n & ~63u;
	uint32		done = 0;
	uint32		np = 0;

	if (nbytes > sp->len)
		return false;
	src = sp->ptr;
	while (done < n_vec)
	{
		uint64		words[64];
		const uint32 chunk = Min(n_vec - done, 4096u);
		const uint32 nwords = chunk >> 6;

		memcpy(words, src + (done >> 3), (size_t) nwords * sizeof(uint64));
		sift_colk->bits_to_flags(words, chunk, flags + done);
		if (np_out != NULL)
			np += (uint32) sift_colk->bits_count(words, nwords);
		done += chunk;
	}
	for (uint32 i = done; i < n; i++)
	{
		const uint8 f = (src[i >> 3] >> (i & 7u)) & 1u;

		flags[i] = f;
		np += f;
	}
	if (np_out != NULL)
		*np_out = np;
	sp->ptr += nbytes;
	sp->len -= (size_t) nbytes;
	return true;
}

bool
sift_soa_get_bitmap(SiftSpan *sp, uint32 n, uint8 *flags)
{
	return soa_get_bitmap_counted(sp, n, flags, NULL);
}

uint8
sift_soa_encode_u64(const uint64 *vals, uint32 n, bool is_signed,
					bool allow_exc, SiftPartBuf *out)
{
	uint64		min_v = 0,
				max_v = 0;
	uint32		nruns = 1;
	uint64		rle_bytes = 0;
	uint64		for_bytes = PG_UINT64_MAX;
	uint64		delta_bytes = PG_UINT64_MAX;
	uint64		exc_bytes = PG_UINT64_MAX;
	uint64		for_base = 0;
	uint8		for_bw = 64;
	int64		delta_min = 0;
	uint8		delta_bw = 64;
	uint8		exc_bw = 0;
	uint32		exc_cnt = 0;
	uint8		best_codec = SIFT_SOA_CODEC_FOR_BP;
	uint64		best_bytes = PG_UINT64_MAX;

	if (n == 0)
		return SIFT_SOA_CODEC_OMIT;
	sift_soa_scan_minmax_nruns(vals, n, is_signed, &min_v, &max_v, &nruns);
	if (min_v == 0 && max_v == 0)
		return SIFT_SOA_CODEC_OMIT;
	if (min_v == max_v)
	{
		sift_pag_put_varint(out, is_signed ? sift_zigzag((int64) vals[0]) : vals[0]);
		return SIFT_SOA_CODEC_CONST;
	}

	/* 1. Cost of FOR + bitpack */
	{
		const uint64 range = max_v - min_v;

		for_base = min_v;
		for_bw = bits_needed_u64(range);
		for_bytes = varint_len_u64(is_signed ? sift_zigzag((int64) for_base) : for_base) + 1u +
			(((uint64) n * for_bw + 7u) >> 3);
		best_codec = SIFT_SOA_CODEC_FOR_BP;
		best_bytes = for_bytes;
	}

	/* 2. Cost of RLE */
	if (nruns < n)
	{
		uint32		run = 1;

		rle_bytes = varint_len_u64(nruns);
		for (uint32 i = 1; i <= n; i++)
		{
			if (i == n || vals[i] != vals[i - 1])
			{
				const uint64 v = vals[i - 1];

				rle_bytes += varint_len_u64(is_signed ? sift_zigzag((int64) v) : v) + varint_len_u64(run);
				run = 1;
			}
			else
				run++;
		}
		if (rle_bytes < best_bytes)
		{
			best_bytes = rle_bytes;
			best_codec = SIFT_SOA_CODEC_RLE;
		}
	}

	/* 3. Cost of Delta + FOR + bitpack */
	if (n > 1)
	{
		int64		dmin,
					dmax;

		sift_soa_delta_minmax(vals, n, &dmin, &dmax);
		delta_min = dmin;
		delta_bw = bits_needed_u64((uint64) dmax - (uint64) dmin);
		delta_bytes = varint_len_u64(is_signed ? sift_zigzag((int64) vals[0]) : vals[0]) +
			varint_len_u64(sift_zigzag(dmin)) + 1u +
			(((uint64) (n - 1u) * delta_bw + 7u) >> 3);
		if (delta_bytes < best_bytes)
		{
			best_bytes = delta_bytes;
			best_codec = SIFT_SOA_CODEC_DELTA_FOR;
		}
	}

	/* 4. Cost of Min lossless width + exceptions (when outliers inflate bitwidth) */
	if (allow_exc && n >= 16 && for_bw > 8)
	{
		static const uint8 cand_bw[] = {4, 8, 12, 16, 24, 32};

		for (size_t ci = 0; ci < lengthof(cand_bw); ci++)
		{
			const uint8 bw = cand_bw[ci];
			const uint64 lim = (UINT64_C(1) << bw) - 1u;
			uint32		nexc = 0;
			uint64		extra_eb = 0;
			uint64		eb;

			if (bw >= for_bw)
				break;
			if (!sift_soa_exc_scan(vals, n, for_base, lim, is_signed, n / 4u, &nexc, &extra_eb))
				continue;
			eb = varint_len_u64(is_signed ? sift_zigzag((int64) for_base) : for_base) + 1u +
				(((uint64) n * bw + 7u) >> 3) + extra_eb + varint_len_u64(nexc);
			if (nexc > 0 && eb < exc_bytes)
			{
				exc_bytes = eb;
				exc_bw = bw;
				exc_cnt = nexc;
			}
		}
		if (exc_bytes < best_bytes)
		{
			best_bytes = exc_bytes;
			best_codec = SIFT_SOA_CODEC_WIDTH_EXC;
		}
	}

	/* Emit chosen codec */
	if (best_codec == SIFT_SOA_CODEC_RLE)
	{
		uint32		run = 1;

		sift_pag_put_varint(out, nruns);
		for (uint32 i = 1; i <= n; i++)
		{
			if (i == n || vals[i] != vals[i - 1])
			{
				const uint64 v = vals[i - 1];

				sift_pag_put_varint(out, is_signed ? sift_zigzag((int64) v) : v);
				sift_pag_put_varint(out, run);
				run = 1;
			}
			else
				run++;
		}
		return SIFT_SOA_CODEC_RLE;
	}
	if (best_codec == SIFT_SOA_CODEC_DELTA_FOR)
	{
		uint64	   *tmp = palloc_array(uint64, n - 1u);

		sift_soa_sub_delta_u64(vals, n, (uint64) delta_min, tmp);
		sift_pag_put_varint(out, is_signed ? sift_zigzag((int64) vals[0]) : vals[0]);
		sift_pag_put_varint(out, sift_zigzag(delta_min));
		sift_pag_put_u8(out, delta_bw);
		bp_encode(tmp, n - 1u, delta_bw, out);
		pfree(tmp);
		return SIFT_SOA_CODEC_DELTA_FOR;
	}
	if (best_codec == SIFT_SOA_CODEC_WIDTH_EXC)
	{
		uint64	   *tmp = palloc_array(uint64, n);
		const uint64 lim = (UINT64_C(1) << exc_bw) - 1u;
		uint32		prev_idx = 0;

		for (uint32 i = 0; i < n; i++)
		{
			const uint64 d = vals[i] - for_base;

			tmp[i] = d <= lim ? d : 0;
		}
		sift_pag_put_varint(out, is_signed ? sift_zigzag((int64) for_base) : for_base);
		sift_pag_put_u8(out, exc_bw);
		bp_encode(tmp, n, exc_bw, out);
		pfree(tmp);
		sift_pag_put_varint(out, exc_cnt);
		for (uint32 i = 0; i < n; i++)
		{
			if (vals[i] - for_base > lim)
			{
				sift_pag_put_varint(out, i - prev_idx);
				sift_pag_put_varint(out, is_signed ? sift_zigzag((int64) vals[i]) : vals[i]);
				prev_idx = i;
			}
		}
		return SIFT_SOA_CODEC_WIDTH_EXC;
	}
	/* Default: FOR + bitpack */
	{
		uint64	   *tmp = palloc_array(uint64, n);

		sift_soa_sub_base_u64(vals, n, for_base, tmp);
		sift_pag_put_varint(out, is_signed ? sift_zigzag((int64) for_base) : for_base);
		sift_pag_put_u8(out, for_bw);
		bp_encode(tmp, n, for_bw, out);
		pfree(tmp);
		return SIFT_SOA_CODEC_FOR_BP;
	}
}

bool
sift_soa_decode_u64(uint8 codec, const uint8 *data, uint32 len,
					uint32 n, bool is_signed, uint64 *out)
{
	SiftSpan	sp = sift_span_make(data, len);
	uint64		v;

	if (n == 0)
		return len == 0;
	switch (codec)
	{
		case SIFT_SOA_CODEC_OMIT:
			memset(out, 0, (size_t) n * sizeof(uint64));
			return len == 0;

		case SIFT_SOA_CODEC_CONST:
			if (!sift_span_try_read_varint(&sp, &v) || !sift_span_empty(sp))
				return false;
			if (is_signed)
				v = (uint64) sift_unzigzag(v);
			for (uint32 i = 0; i < n; i++)
				out[i] = v;
			return true;

		case SIFT_SOA_CODEC_RLE:
			{
				uint32		nruns,
							pos = 0;

				if (!sift_span_try_read_varint32(&sp, &nruns) || nruns == 0 || nruns > n)
					return false;
				for (uint32 r = 0; r < nruns; r++)
				{
					uint32		run;

					if (!sift_span_try_read_varint(&sp, &v) || !sift_span_try_read_varint32(&sp, &run) ||
						run == 0 || run > n - pos)
						return false;
					if (is_signed)
						v = (uint64) sift_unzigzag(v);
					for (uint32 k = 0; k < run; k++)
						out[pos++] = v;
				}
				return pos == n && sift_span_empty(sp);
			}

		case SIFT_SOA_CODEC_FOR_BP:
			{
				uint64		base;
				uint8		bw;

				if (!sift_span_try_read_varint(&sp, &base) || !sift_span_try_read_u8(&sp, &bw))
					return false;
				if (is_signed)
					base = (uint64) sift_unzigzag(base);
				return bp_decode_for(&sp, n, bw, base, out) && sift_span_empty(sp);
			}

		case SIFT_SOA_CODEC_DELTA_FOR:
			{
				uint64		first,
							dmin_u;
				uint8		bw;

				if (!sift_span_try_read_varint(&sp, &first) ||
					!sift_span_try_read_varint(&sp, &dmin_u) ||
					!sift_span_try_read_u8(&sp, &bw))
					return false;
				if (is_signed)
					first = (uint64) sift_unzigzag(first);
				dmin_u = (uint64) sift_unzigzag(dmin_u);
				return bp_decode_delta_for(&sp, n, bw, first, dmin_u, out) && sift_span_empty(sp);
			}

		case SIFT_SOA_CODEC_WIDTH_EXC:
			{
				uint64		base;
				uint8		bw;
				uint32		nexc,
							idx = 0;

				if (!sift_span_try_read_varint(&sp, &base) || !sift_span_try_read_u8(&sp, &bw))
					return false;
				if (is_signed)
					base = (uint64) sift_unzigzag(base);
				if (!bp_decode_for(&sp, n, bw, base, out))
					return false;
				if (!sift_span_try_read_varint32(&sp, &nexc) || nexc > n)
					return false;
				for (uint32 e = 0; e < nexc; e++)
				{
					uint32		delta;

					if (!sift_span_try_read_varint32(&sp, &delta) || delta > n - 1u - idx)
						return false;
					idx += delta;
					if (!sift_span_try_read_varint(&sp, &v))
						return false;
					out[idx] = is_signed ? (uint64) sift_unzigzag(v) : v;
				}
				return sift_span_empty(sp);
			}

		default:
			return false;
	}
}

bool
sift_soa_get_sub_vec(SiftSpan *sp, uint32 n, bool is_signed, uint64 *out)
{
	uint8		codec;
	uint32		len = 0;

	if (!sift_span_try_read_u8(sp, &codec))
		return false;
	if (codec == SIFT_SOA_CODEC_OMIT)
	{
		if (n > 0)
			memset(out, 0, (size_t) n * sizeof(uint64));
		return true;
	}
	if (!sift_span_try_read_varint32(sp, &len) || len > sp->len)
		return false;
	if (!sift_soa_decode_u64(codec, sp->ptr, len, n, is_signed, out))
		return false;
	sp->ptr += len;
	sp->len -= len;
	return true;
}

uint8 *
sift_soa_get_present(SiftSpan *sp, uint32 n, uint32 *np_out)
{
	uint8	   *present = palloc_array(uint8, n);

	if (!soa_get_bitmap_counted(sp, n, present, np_out))
	{
		pfree(present);
		return NULL;
	}
	return present;
}

void
sift_soa_put_sub_vec(SiftPartBuf *out, const uint64 *vals, uint32 n,
					 bool is_signed, bool allow_exc)
{
	SiftPartBuf tmp = {0};
	const uint8 codec = sift_soa_encode_u64(vals, n, is_signed, allow_exc, &tmp);

	sift_pag_put_u8(out, codec);
	if (codec != SIFT_SOA_CODEC_OMIT)
	{
		sift_pag_put_varint(out, tmp.len);
		sift_part_buf_append(out, tmp.data, tmp.len);
	}
	sift_part_buf_free(&tmp);
}

void
sift_soa_put_meas_head(SiftPartBuf *out, uint8 mflags, const uint64 *cnt, const uint64 *flg, uint32 n,
					   const uint64 *rows)
{
	const bool	alias = rows != NULL && sift_soa_vec_equal_u64(cnt, rows, n);
	bool		has_extrema = false;

	sift_phase_visit(sift_resource_id(col_preagg_soa_codec, put_meas_head_visits, count));
	for (uint32 i = 0; i < n; i++)
		if (((uint32) flg[i] & SIFT_PM_EXTREMA_MASK) != 0)
		{
			has_extrema = true;
			break;
		}
	sift_pag_put_u8(out, mflags | (alias ? SIFT_SOA_MEAS_CNT_ALIAS_ROWS : 0) |
					(has_extrema ? SIFT_SOA_MEAS_SPLIT_EXTREMA : 0));
	if (!alias)
		sift_soa_put_sub_vec(out, cnt, n, false, false);
	if (has_extrema)
	{
		uint64	   *buf = palloc_array(uint64, (size_t) n * 3u);
		uint64	   *lo = buf;
		uint64	   *nmin = buf + n;
		uint64	   *nmax = buf + (size_t) n * 2u;

		for (uint32 i = 0; i < n; i++)
		{
			const uint32 f = (uint32) flg[i];

			lo[i] = f & ~SIFT_PM_EXTREMA_MASK;
			nmin[i] = (f >> SIFT_PM_COUNT_SHIFT_MIN) & SIFT_PM_COUNT_MASK;
			nmax[i] = (f >> SIFT_PM_COUNT_SHIFT_MAX) & SIFT_PM_COUNT_MASK;
		}
		sift_soa_put_sub_vec(out, lo, n, false, false);
		sift_soa_put_sub_vec(out, nmin, n, false, false);
		sift_soa_put_sub_vec(out, nmax, n, false, false);
		pfree(buf);
	}
	else
		sift_soa_put_sub_vec(out, flg, n, false, false);
}

bool
sift_soa_get_meas_head(SiftSpan *sp, uint32 n, const uint64 *rows, uint8 *mflags, SiftPreaggMeasure *dst)
{
	uint64	   *cnt = palloc_array(uint64, n);
	uint64	   *flg = palloc_array(uint64, n);
	bool		ok = sift_span_try_read_u8(sp, mflags);

	sift_phase_visit(sift_resource_id(col_preagg_soa_codec, get_meas_head_visits, count));
	if (ok && (*mflags & SIFT_SOA_MEAS_CNT_ALIAS_ROWS))
	{
		ok = rows != NULL;
		if (ok)
			memcpy(cnt, rows, (size_t) n * sizeof(uint64));
	}
	else if (ok)
		ok = sift_soa_get_sub_vec(sp, n, false, cnt);
	ok = ok && sift_soa_get_sub_vec(sp, n, false, flg);
	for (uint32 i = 0; ok && i < n; i++)
	{
		dst[i].count_nonnull = cnt[i];
		dst[i].flags = (uint32) flg[i];
	}
	if (ok && (*mflags & SIFT_SOA_MEAS_SPLIT_EXTREMA))
	{
		ok = sift_soa_get_sub_vec(sp, n, false, cnt) &&
			sift_soa_get_sub_vec(sp, n, false, flg);
		for (uint32 i = 0; ok && i < n; i++)
		{
			if (cnt[i] > SIFT_PM_COUNT_MASK || flg[i] > SIFT_PM_COUNT_MASK)
			{
				ok = false;
				break;
			}
			dst[i].flags = (dst[i].flags & ~SIFT_PM_EXTREMA_MASK) |
				((uint32) cnt[i] << SIFT_PM_COUNT_SHIFT_MIN) |
				((uint32) flg[i] << SIFT_PM_COUNT_SHIFT_MAX);
		}
	}
	pfree(cnt);
	pfree(flg);
	return ok;
}
