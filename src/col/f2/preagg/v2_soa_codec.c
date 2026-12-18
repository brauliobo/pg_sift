/*
 * col/f2/preagg/v2_soa_codec.c - Per-stream vector codecs for PAG2 v8 SoA blocks
 * (const, RLE, FOR+bitpack, delta+FOR+bitpack, min-width+exceptions, presence bitmaps).
 */
/* check-memory: allow-allocs bounded scratch buffers for per-block vector encoding */
#include "core/host.h"

#include "col/f2/preagg/measure.h"
#include "col/f2/preagg/v2_soa_int.h"
#include "core/bounds.h"
#include "core/span.h"
#include "core/varint.h"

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

static void
bp_encode(const uint64 *vals, uint32 n, uint8 bw, SiftPartBuf *out)
{
	uint64		nbytes;
	uint64		base;
	uint8	   *dst;
	uint64		bitpos = 0;
	uint64		mask;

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
	memset(dst, 0, (size_t) nbytes);
	mask = (UINT64_C(1) << bw) - 1u;
	for (uint32 i = 0; i < n; i++)
	{
		uint64		v = vals[i] & mask;
		uint64		byte_i = bitpos >> 3;
		uint32		bit_off = (uint32) (bitpos & 7u);
		uint32		rem = bw;

		while (rem > 0)
		{
			const uint32 take = Min(rem, 8u - bit_off);

			dst[byte_i] |= (uint8) ((v & ((1u << take) - 1u)) << bit_off);
			v >>= take;
			rem -= take;
			byte_i++;
			bit_off = 0;
		}
		bitpos += bw;
	}
	out->len = base + nbytes;
}

static bool
bp_decode(SiftSpan *sp, uint32 n, uint8 bw, uint64 *out)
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
		if (n > 0)
			memset(out, 0, (size_t) n * sizeof(uint64));
		return true;
	}
	if (bw == 64)
		return sift_span_try_read_bytes(sp, out, (size_t) n * sizeof(uint64));
	nbytes = ((uint64) n * bw + 7u) >> 3;
	if (nbytes > sp->len)
		return false;
	src = sp->ptr;
	if (bw == 8)
		for (; i < n; i++)
			out[i] = src[i];
	else if (bw == 16)
		for (; i < n; i++)
		{
			uint16		v16;

			memcpy(&v16, src + (size_t) i * 2u, 2u);
			out[i] = v16;
		}
	else if (bw == 32)
		for (; i < n; i++)
		{
			uint32		v32;

			memcpy(&v32, src + (size_t) i * 4u, 4u);
			out[i] = v32;
		}
	else
	{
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
			out[i] = v;
		}
	}
	sp->ptr += nbytes;
	sp->len -= (size_t) nbytes;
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

	if (nbytes == 0)
		return;
	sift_part_buf_reserve(out, base + nbytes);
	dst = (uint8 *) out->data + base;
	memset(dst, 0, (size_t) nbytes);
	for (uint32 i = 0; i < n; i++)
		if (flags[i] != 0)
			dst[i >> 3] |= (uint8) (1u << (i & 7u));
	out->len = base + nbytes;
}

bool
sift_soa_get_bitmap(SiftSpan *sp, uint32 n, uint8 *flags)
{
	const uint64 nbytes = ((uint64) n + 7u) >> 3;
	const uint8 *src;

	if (nbytes > sp->len)
		return false;
	src = sp->ptr;
	for (uint32 i = 0; i < n; i++)
		flags[i] = (src[i >> 3] >> (i & 7u)) & 1u;
	sp->ptr += nbytes;
	sp->len -= (size_t) nbytes;
	return true;
}

uint8
sift_soa_encode_u64(const uint64 *vals, uint32 n, bool is_signed,
					bool prefer_delta, bool allow_exc, SiftPartBuf *out)
{
	bool		all_zero = true;
	bool		all_const = true;
	uint64		min_u = vals[0],
				max_u = vals[0];
	int64		min_s = (int64) vals[0],
				max_s = (int64) vals[0];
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
	for (uint32 i = 0; i < n; i++)
	{
		const uint64 u = vals[i];
		const int64 s = (int64) u;

		if (u != 0)
			all_zero = false;
		if (u != vals[0])
			all_const = false;
		if (u < min_u)
			min_u = u;
		if (u > max_u)
			max_u = u;
		if (s < min_s)
			min_s = s;
		if (s > max_s)
			max_s = s;
		if (i > 0 && u != vals[i - 1])
			nruns++;
	}
	if (all_zero)
		return SIFT_SOA_CODEC_OMIT;
	if (all_const)
	{
		sift_pag_put_varint(out, is_signed ? sift_zigzag((int64) vals[0]) : vals[0]);
		return SIFT_SOA_CODEC_CONST;
	}

	/* 1. Cost of FOR + bitpack */
	{
		const uint64 range = is_signed ? ((uint64) max_s - (uint64) min_s) : (max_u - min_u);

		for_base = is_signed ? (uint64) min_s : min_u;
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
	if (n > 1 && (prefer_delta || for_bw > 8))
	{
		int64		dmin = (int64) (vals[1] - vals[0]);
		int64		dmax = dmin;

		for (uint32 i = 2; i < n; i++)
		{
			const int64 d = (int64) (vals[i] - vals[i - 1]);

			if (d < dmin)
				dmin = d;
			if (d > dmax)
				dmax = d;
		}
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
			uint32		prev_idx = 0;
			uint64		eb;

			if (bw >= for_bw)
				break;
			eb = varint_len_u64(is_signed ? sift_zigzag((int64) for_base) : for_base) + 1u +
				(((uint64) n * bw + 7u) >> 3);
			for (uint32 i = 0; i < n; i++)
			{
				const uint64 d = vals[i] - for_base;

				if (d > lim)
				{
					nexc++;
					eb += varint_len_u64(i - prev_idx) +
						varint_len_u64(is_signed ? sift_zigzag((int64) vals[i]) : vals[i]);
					prev_idx = i;
				}
			}
			eb += varint_len_u64(nexc);
			if (nexc > 0 && nexc <= n / 4u && eb < exc_bytes)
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

		for (uint32 i = 1; i < n; i++)
			tmp[i - 1u] = (vals[i] - vals[i - 1u]) - (uint64) delta_min;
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

		for (uint32 i = 0; i < n; i++)
			tmp[i] = vals[i] - for_base;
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
				if (!bp_decode(&sp, n, bw, out) || !sift_span_empty(sp))
					return false;
				for (uint32 i = 0; i < n; i++)
					out[i] += base;
				return true;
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
				out[0] = first;
				if (n > 1)
				{
					if (!bp_decode(&sp, n - 1u, bw, out + 1))
						return false;
					for (uint32 i = 1; i < n; i++)
						out[i] = out[i - 1u] + dmin_u + out[i];
				}
				return sift_span_empty(sp);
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
				if (!bp_decode(&sp, n, bw, out))
					return false;
				for (uint32 i = 0; i < n; i++)
					out[i] += base;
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
	uint32		np = 0;

	if (!sift_soa_get_bitmap(sp, n, present))
	{
		pfree(present);
		return NULL;
	}
	if (np_out != NULL)
	{
		for (uint32 i = 0; i < n; i++)
			np += present[i];
		*np_out = np;
	}
	return present;
}

void
sift_soa_put_sub_vec(SiftPartBuf *out, const uint64 *vals, uint32 n,
					 bool is_signed, bool prefer_delta, bool allow_exc)
{
	SiftPartBuf tmp = {0};
	const uint8 codec = sift_soa_encode_u64(vals, n, is_signed, prefer_delta, allow_exc, &tmp);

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
		sift_soa_put_sub_vec(out, cnt, n, false, false, false);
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
		sift_soa_put_sub_vec(out, lo, n, false, false, false);
		sift_soa_put_sub_vec(out, nmin, n, false, false, false);
		sift_soa_put_sub_vec(out, nmax, n, false, false, false);
		pfree(buf);
	}
	else
		sift_soa_put_sub_vec(out, flg, n, false, false, false);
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
