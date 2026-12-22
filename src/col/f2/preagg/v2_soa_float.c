/*
 * col/f2/preagg/v2_soa_float.c - Columnar float measures of PAG2 v8 SoA blocks: sums, compensation terms and extrema as
 * float8 vectors (omitted, constant, exact int64 or raw), singleton cells elided, IEEE-754 bits kept exactly.
 */
/* check-memory: allow-allocs bounded per-block columnar float buffers (<= 2048 cells/block) */
#include "core/host.h"

#include "col/f2/preagg/v2_soa_int.h"
#include "core/cpu.h"
#include "core/varint.h"

#include <math.h>

#if defined(__x86_64__)
#include <immintrin.h>
#elif defined(SIFT_HAVE_NEON)
#include <arm_neon.h>
#endif

static inline bool
f8_is_exact_scaled_i64(double d, int shift, int64 *out)
{
	double		scaled;
	int64		iv;
	double		back;

	if (!isfinite(d))
		return false;
	scaled = shift == 0 ? d : ldexp(d, shift);
	if (!isfinite(scaled) || scaled < -4503599627370496.0 || scaled > 4503599627370496.0)
		return false;
	iv = (int64) scaled;
	back = shift == 0 ? (double) iv : ldexp((double) iv, -shift);
	if (memcmp(&d, &back, sizeof(double)) != 0)
		return false;
	*out = iv;
	return true;
}

static inline int
f8_needed_shift(double d, int shift)
{
	uint64		bits;
	int			exp;
	uint64		mant;
	int			need;
	int64		iv;

	if (!isfinite(d))
		return SIFT_SOA_F8_SCALE_SHIFTS + 1;
	memcpy(&bits, &d, sizeof(bits));
	if (bits == 0)
		return shift;
	if (bits == (UINT64_C(1) << 63))
		return SIFT_SOA_F8_SCALE_SHIFTS + 1;
	exp = (int) ((bits >> 52) & 0x7FFu) - 1023;
	mant = bits & ((UINT64_C(1) << 52) - 1u);
	need = 52 - (mant == 0 ? 52 : __builtin_ctzll(mant)) - exp;
	if (need < shift)
		need = shift;
	if (need > SIFT_SOA_F8_SCALE_SHIFTS || !f8_is_exact_scaled_i64(d, need, &iv))
		return SIFT_SOA_F8_SCALE_SHIFTS + 1;
	return need;
}

static void
pack_f8_vec(const double *vals, uint32 n, SiftPartBuf *out)
{
	const double pos_zero = 0.0;
	bool		all_zero = true;
	bool		all_const = true;
	int			shift = 0;

	for (uint32 i = 0; i < n; i++)
	{
		if (all_zero && memcmp(&vals[i], &pos_zero, sizeof(double)) != 0)
			all_zero = false;
		if (all_const && i > 0 && memcmp(&vals[i], &vals[0], sizeof(double)) != 0)
			all_const = false;
		if (shift <= SIFT_SOA_F8_SCALE_SHIFTS)
			shift = f8_needed_shift(vals[i], shift);
	}
	if (all_zero)
	{
		sift_pag_put_u8(out, SIFT_SOA_F8_OMIT);
		return;
	}
	if (all_const)
	{
		sift_pag_put_u8(out, SIFT_SOA_F8_CONST);
		sift_part_buf_append(out, &vals[0], sizeof(double));
		return;
	}
	if (shift <= SIFT_SOA_F8_SCALE_SHIFTS)
	{
		bool		ok = true;
		uint64	   *iv = palloc_array(uint64, n);

		for (uint32 i = 0; i < n; i++)
		{
			int64		v;

			if (!f8_is_exact_scaled_i64(vals[i], shift, &v))
			{
				ok = false;
				break;
			}
			iv[i] = (uint64) v;
		}
		if (ok)
		{
			if (shift == 0)
				sift_pag_put_u8(out, SIFT_SOA_F8_INT64);
			else
			{
				sift_pag_put_u8(out, SIFT_SOA_F8_SCALED_I64);
				sift_pag_put_u8(out, (uint8) shift);
			}
			sift_soa_put_sub_vec(out, iv, n, true, true);
			pfree(iv);
			return;
		}
		pfree(iv);
	}
	sift_pag_put_u8(out, SIFT_SOA_F8_RAW);
	sift_part_buf_append(out, vals, (size_t) n * sizeof(double));
}

static inline bool
float_meas_is_present(const SiftPreaggMeasure *pm)
{
	return pm->count_nonnull > 0 ||
		(pm->flags & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_HAS_NONNAN)) != 0;
}

static void
pack_float_payload(const SiftPreaggMeasure *pms, uint32 n, SiftPartBuf *out)
{
	const double pos_zero = 0.0;
	uint8	   *present = palloc0_array(uint8, n);
	uint32		np = 0;
	uint32		n_lo = 0;
	uint32		n_ns = 0;
	bool		max_eq_min = true;
	uint8		fflags = 0;

	for (uint32 i = 0; i < n; i++)
	{
		const SiftPreaggMeasure *pm = &pms[i];

		if (!float_meas_is_present(pm))
			continue;
		present[i] = 1;
		np++;
		if (memcmp(&pm->u.f.sum_lo, &pos_zero, sizeof(double)) != 0)
			n_lo++;
		if (memcmp(&pm->u.f.min_f, &pm->u.f.sum_hi, sizeof(double)) != 0 ||
			memcmp(&pm->u.f.max_f, &pm->u.f.sum_hi, sizeof(double)) != 0)
		{
			n_ns++;
			if (memcmp(&pm->u.f.min_f, &pm->u.f.max_f, sizeof(double)) != 0)
				max_eq_min = false;
		}
	}
	if (np == n)
		fflags |= SIFT_SOA_FMEAS_ALL_PRESENT;
	if (n_lo > 0)
		fflags |= SIFT_SOA_FMEAS_HAS_SUM_LO;
	if (n_ns > 0)
	{
		fflags |= SIFT_SOA_FMEAS_HAS_EXTREMA;
		if (n_ns == np)
			fflags |= SIFT_SOA_FMEAS_ALL_NON_SING;
		if (max_eq_min)
			fflags |= SIFT_SOA_FMEAS_MIN_IS_MAX;
	}
	sift_pag_put_u8(out, fflags);
	if (!(fflags & SIFT_SOA_FMEAS_ALL_PRESENT))
		sift_soa_put_bitmap(present, n, out);
	if (np > 0)
	{
		double	   *sum_hi = palloc_array(double, np);
		uint32		p = 0;

		for (uint32 i = 0; i < n; i++)
			if (present[i])
				sum_hi[p++] = pms[i].u.f.sum_hi;
		pack_f8_vec(sum_hi, np, out);
		pfree(sum_hi);

		if (n_lo > 0)
		{
			uint8	   *lo_bm = palloc0_array(uint8, np);
			double	   *lo_vals = palloc_array(double, n_lo);
			uint32		lp = 0;

			p = 0;
			for (uint32 i = 0; i < n; i++)
			{
				if (!present[i])
					continue;
				if (memcmp(&pms[i].u.f.sum_lo, &pos_zero, sizeof(double)) != 0)
				{
					lo_bm[p] = 1;
					lo_vals[lp++] = pms[i].u.f.sum_lo;
				}
				p++;
			}
			sift_soa_put_bitmap(lo_bm, np, out);
			pack_f8_vec(lo_vals, n_lo, out);
			pfree(lo_vals);
			pfree(lo_bm);
		}
		if (n_ns > 0)
		{
			uint8	   *ns_bm = (n_ns < np) ? palloc0_array(uint8, np) : NULL;
			double	   *mins = palloc_array(double, n_ns);
			double	   *maxs = max_eq_min ? NULL : palloc_array(double, n_ns);
			uint32		nsp = 0;

			p = 0;
			for (uint32 i = 0; i < n; i++)
			{
				const SiftPreaggMeasure *pm = &pms[i];

				if (!present[i])
					continue;
				if (memcmp(&pm->u.f.min_f, &pm->u.f.sum_hi, sizeof(double)) != 0 ||
					memcmp(&pm->u.f.max_f, &pm->u.f.sum_hi, sizeof(double)) != 0)
				{
					if (ns_bm != NULL)
						ns_bm[p] = 1;
					mins[nsp] = pm->u.f.min_f;
					if (maxs != NULL)
						maxs[nsp] = pm->u.f.max_f;
					nsp++;
				}
				p++;
			}
			if (ns_bm != NULL)
			{
				sift_soa_put_bitmap(ns_bm, np, out);
				pfree(ns_bm);
			}
			pack_f8_vec(mins, n_ns, out);
			pfree(mins);
			if (maxs != NULL)
			{
				pack_f8_vec(maxs, n_ns, out);
				pfree(maxs);
			}
		}
	}
	pfree(present);
}

void
sift_soa_pack_float_meas(const SiftPreaggMeasure *pms, uint32 n, const uint64 *rows, SiftPartBuf *out)
{
	uint64	   *cnt = palloc_array(uint64, n);
	uint64	   *flg = palloc_array(uint64, n);
	bool		any_special = false;

	for (uint32 i = 0; i < n; i++)
	{
		cnt[i] = pms[i].count_nonnull;
		flg[i] = pms[i].flags;
		if (pms[i].special != 0)
			any_special = true;
	}
	sift_soa_put_meas_head(out, SIFT_SOA_MEAS_IS_FLOAT | SIFT_SOA_MEAS_FLOAT_SOA |
						   (any_special ? SIFT_SOA_MEAS_HAS_SPECIAL : 0), cnt, flg, n, rows);
	if (any_special)
	{
		uint64	   *spv = palloc_array(uint64, n);

		for (uint32 i = 0; i < n; i++)
			spv[i] = pms[i].special;
		sift_soa_put_sub_vec(out, spv, n, false, false);
		pfree(spv);
	}
	pack_float_payload(pms, n, out);
	pfree(cnt);
	pfree(flg);
}

static bool
unpack_f8_vec(SiftSpan *sp, uint32 n, double *out)
{
	uint8		tag;

	if (!sift_span_try_read_u8(sp, &tag))
		return false;
	if (tag == SIFT_SOA_F8_OMIT)
	{
		memset(out, 0, (size_t) n * sizeof(double));
		return true;
	}
	if (tag == SIFT_SOA_F8_CONST)
	{
		double		v;

		if (!sift_span_try_read_bytes(sp, &v, sizeof(double)))
			return false;
		for (uint32 i = 0; i < n; i++)
			out[i] = v;
		return true;
	}
	if (tag == SIFT_SOA_F8_INT64 || tag == SIFT_SOA_F8_SCALED_I64)
	{
		uint8		shift = 0;
		uint64	   *iv;

		if (tag == SIFT_SOA_F8_SCALED_I64 &&
			(!sift_span_try_read_u8(sp, &shift) || shift == 0 || shift > SIFT_SOA_F8_SCALE_SHIFTS))
			return false;
		iv = palloc_array(uint64, n);
		if (!sift_soa_get_sub_vec(sp, n, true, iv))
		{
			pfree(iv);
			return false;
		}
		for (uint32 i = 0; i < n; i++)
			out[i] = shift == 0 ? (double) (int64) iv[i] : ldexp((double) (int64) iv[i], -(int) shift);
		pfree(iv);
		return true;
	}
	if (tag == SIFT_SOA_F8_RAW)
		return sift_span_try_read_bytes(sp, out, (size_t) n * sizeof(double));
	return false;
}

bool
sift_soa_unpack_float_payload(SiftSpan *sp, uint32 n, SiftPreaggMeasure *dst)
{
	uint8		fflags;
	uint8	   *present = NULL;
	uint32		np = 0;
	double	   *sum_hi = NULL;
	uint8	   *lo_bm = NULL;
	double	   *lo_vals = NULL;
	uint8	   *ns_bm = NULL;
	double	   *mins = NULL;
	double	   *maxs = NULL;
	uint32		n_lo = 0;
	uint32		n_ns = 0;
	bool		ok = false;

	if (!sift_span_try_read_u8(sp, &fflags) || (fflags & ~SIFT_SOA_FMEAS_VALID_MASK) != 0)
		return false;
	if (!(fflags & SIFT_SOA_FMEAS_HAS_EXTREMA) &&
		(fflags & (SIFT_SOA_FMEAS_ALL_NON_SING | SIFT_SOA_FMEAS_MIN_IS_MAX)) != 0)
		return false;
	if (fflags & SIFT_SOA_FMEAS_ALL_PRESENT)
		np = n;
	else
	{
		present = sift_soa_get_present(sp, n, &np);
		if (present == NULL)
			return false;
	}
	if (np == 0)
	{
		if ((fflags & (SIFT_SOA_FMEAS_HAS_SUM_LO | SIFT_SOA_FMEAS_HAS_EXTREMA)) != 0)
			goto fail;
		ok = true;
		goto fail;
	}
	sum_hi = palloc_array(double, np);
	if (!unpack_f8_vec(sp, np, sum_hi))
		goto fail;
	if (fflags & SIFT_SOA_FMEAS_HAS_SUM_LO)
	{
		lo_bm = sift_soa_get_present(sp, np, &n_lo);
		if (lo_bm == NULL || n_lo == 0)
			goto fail;
		lo_vals = palloc_array(double, n_lo);
		if (!unpack_f8_vec(sp, n_lo, lo_vals))
			goto fail;
	}
	if (fflags & SIFT_SOA_FMEAS_HAS_EXTREMA)
	{
		if (fflags & SIFT_SOA_FMEAS_ALL_NON_SING)
			n_ns = np;
		else
		{
			ns_bm = sift_soa_get_present(sp, np, &n_ns);
			if (ns_bm == NULL || n_ns == 0)
				goto fail;
		}
		mins = palloc_array(double, n_ns);
		if (!unpack_f8_vec(sp, n_ns, mins))
			goto fail;
		if (!(fflags & SIFT_SOA_FMEAS_MIN_IS_MAX))
		{
			maxs = palloc_array(double, n_ns);
			if (!unpack_f8_vec(sp, n_ns, maxs))
				goto fail;
		}
	}
	{
		const bool	has_lo = (fflags & SIFT_SOA_FMEAS_HAS_SUM_LO) != 0;
		const bool	has_ext = (fflags & SIFT_SOA_FMEAS_HAS_EXTREMA) != 0;
		const bool	all_ns = (fflags & SIFT_SOA_FMEAS_ALL_NON_SING) != 0;
		const bool	max_eq_min = (fflags & SIFT_SOA_FMEAS_MIN_IS_MAX) != 0;
		uint32		p = 0;
		uint32		lp = 0;
		uint32		nsp = 0;

		for (uint32 i = 0; i < n; i++)
		{
			if (present != NULL && !present[i])
				continue;
			dst[i].u.f.sum_hi = sum_hi[p];
			dst[i].u.f.sum_lo = (has_lo && lo_bm[p]) ? lo_vals[lp++] : 0.0;
			if (has_ext && (all_ns || ns_bm[p]))
			{
				dst[i].u.f.min_f = mins[nsp];
				dst[i].u.f.max_f = max_eq_min ? mins[nsp] : maxs[nsp];
				nsp++;
			}
			else
			{
				dst[i].u.f.min_f = sum_hi[p];
				dst[i].u.f.max_f = sum_hi[p];
			}
			p++;
		}
	}
	ok = true;
fail:
	if (maxs != NULL)
		pfree(maxs);
	if (mins != NULL)
		pfree(mins);
	if (ns_bm != NULL)
		pfree(ns_bm);
	if (lo_vals != NULL)
		pfree(lo_vals);
	if (lo_bm != NULL)
		pfree(lo_bm);
	if (sum_hi != NULL)
		pfree(sum_hi);
	if (present != NULL)
		pfree(present);
	return ok;
}

bool
sift_soa_unpack_float_meas(SiftSpan *sp, uint32 n, const uint64 *rows, SiftPreaggMeasure *dst)
{
	uint8		mflags;

	memset(dst, 0, (size_t) n * sizeof(SiftPreaggMeasure));
	if (!sift_soa_get_meas_head(sp, n, rows, &mflags, dst) ||
		!(mflags & SIFT_SOA_MEAS_IS_FLOAT) || !(mflags & SIFT_SOA_MEAS_FLOAT_SOA))
		return false;
	if (mflags & SIFT_SOA_MEAS_HAS_SPECIAL)
	{
		uint64	   *spv = palloc_array(uint64, n);

		if (!sift_soa_get_sub_vec(sp, n, false, spv))
		{
			pfree(spv);
			return false;
		}
		for (uint32 i = 0; i < n; i++)
			dst[i].special = (uint32) spv[i];
		pfree(spv);
	}
	return sift_soa_unpack_float_payload(sp, n, dst);
}

/* ---- SIMD encode helpers for PAG2 SoA integer streams ---- */

static inline uint32
soa_varint_len(uint64 v)
{
	uint8		buf[10];

	return (uint32) (sift_put_varint(buf, v) - buf);
}

#if defined(__x86_64__)
static SIFT_TARGET_AVX2 void
scan_minmax_nruns_avx2(const uint64 *vals, uint32 n, bool is_signed,
					   uint64 *min_out, uint64 *max_out, uint32 *nruns_out)
{
	const uint64 bias_u = is_signed ? UINT64_C(0) : UINT64_C(0x8000000000000000);
	const __m256i bias = _mm256_set1_epi64x((int64) bias_u);
	__m256i		vmin = _mm256_set1_epi64x((int64) (vals[0] ^ bias_u));
	__m256i		vmax = vmin;
	uint32		nruns = 1;
	uint32		i = 1;
	int64		mn_arr[4],
				mx_arr[4];
	int64		mn,
				mx;

	for (; i + 4u <= n; i += 4u)
	{
		const __m256i v = _mm256_loadu_si256((const __m256i *) (vals + i));
		const __m256i prev = _mm256_loadu_si256((const __m256i *) (vals + i - 1));
		const __m256i eq = _mm256_cmpeq_epi64(v, prev);
		const __m256i vb = _mm256_xor_si256(v, bias);

		nruns += 4u - (uint32) __builtin_popcount((uint32) _mm256_movemask_pd((__m256d) eq));
		vmin = _mm256_blendv_epi8(vmin, vb, _mm256_cmpgt_epi64(vmin, vb));
		vmax = _mm256_blendv_epi8(vmax, vb, _mm256_cmpgt_epi64(vb, vmax));
	}
	_mm256_storeu_si256((__m256i *) mn_arr, vmin);
	_mm256_storeu_si256((__m256i *) mx_arr, vmax);
	mn = mn_arr[0];
	mx = mx_arr[0];
	for (int k = 1; k < 4; k++)
	{
		if (mn_arr[k] < mn)
			mn = mn_arr[k];
		if (mx_arr[k] > mx)
			mx = mx_arr[k];
	}
	for (; i < n; i++)
	{
		const int64 vb = (int64) (vals[i] ^ bias_u);

		if (vb < mn)
			mn = vb;
		if (vb > mx)
			mx = vb;
		if (vals[i] != vals[i - 1])
			nruns++;
	}
	*min_out = (uint64) mn ^ bias_u;
	*max_out = (uint64) mx ^ bias_u;
	*nruns_out = nruns;
}

static SIFT_TARGET_AVX2 void
delta_minmax_avx2(const uint64 *vals, uint32 n, int64 *dmin_out, int64 *dmax_out)
{
	int64		dmin = (int64) (vals[1] - vals[0]);
	int64		dmax = dmin;
	__m256i		vmin = _mm256_set1_epi64x(dmin);
	__m256i		vmax = vmin;
	uint32		i = 2;
	int64		mn_arr[4],
				mx_arr[4];

	for (; i + 4u <= n; i += 4u)
	{
		const __m256i cur = _mm256_loadu_si256((const __m256i *) (vals + i));
		const __m256i prev = _mm256_loadu_si256((const __m256i *) (vals + i - 1));
		const __m256i d = _mm256_sub_epi64(cur, prev);

		vmin = _mm256_blendv_epi8(vmin, d, _mm256_cmpgt_epi64(vmin, d));
		vmax = _mm256_blendv_epi8(vmax, d, _mm256_cmpgt_epi64(d, vmax));
	}
	_mm256_storeu_si256((__m256i *) mn_arr, vmin);
	_mm256_storeu_si256((__m256i *) mx_arr, vmax);
	for (int k = 0; k < 4; k++)
	{
		if (mn_arr[k] < dmin)
			dmin = mn_arr[k];
		if (mx_arr[k] > dmax)
			dmax = mx_arr[k];
	}
	for (; i < n; i++)
	{
		const int64 d = (int64) (vals[i] - vals[i - 1]);

		if (d < dmin)
			dmin = d;
		if (d > dmax)
			dmax = d;
	}
	*dmin_out = dmin;
	*dmax_out = dmax;
}

static SIFT_TARGET_AVX2 bool
exc_scan_avx2(const uint64 *vals, uint32 n, uint64 for_base, uint64 lim,
			  bool is_signed, uint32 max_exc, uint32 *nexc_out, uint64 *extra_bytes_out)
{
	const __m256i vbase = _mm256_set1_epi64x((int64) for_base);
	const __m256i vsign = _mm256_set1_epi64x((int64) UINT64_C(0x8000000000000000));
	const __m256i vlim = _mm256_set1_epi64x((int64) (lim ^ UINT64_C(0x8000000000000000)));
	uint32		nexc = 0;
	uint32		prev_idx = 0;
	uint64		eb = 0;
	uint32		i = 0;

	for (; i + 4u <= n; i += 4u)
	{
		const __m256i d = _mm256_sub_epi64(_mm256_loadu_si256((const __m256i *) (vals + i)), vbase);
		const __m256i gt = _mm256_cmpgt_epi64(_mm256_xor_si256(d, vsign), vlim);
		uint32		m = (uint32) _mm256_movemask_pd((__m256d) gt);

		while (m != 0)
		{
			const uint32 idx = i + (uint32) __builtin_ctz(m);

			m &= m - 1u;
			if (++nexc > max_exc)
				return false;
			eb += soa_varint_len(idx - prev_idx) +
				soa_varint_len(is_signed ? sift_zigzag((int64) vals[idx]) : vals[idx]);
			prev_idx = idx;
		}
	}
	for (; i < n; i++)
	{
		if (vals[i] - for_base > lim)
		{
			if (++nexc > max_exc)
				return false;
			eb += soa_varint_len(i - prev_idx) +
				soa_varint_len(is_signed ? sift_zigzag((int64) vals[i]) : vals[i]);
			prev_idx = i;
		}
	}
	*nexc_out = nexc;
	*extra_bytes_out = eb;
	return true;
}

static SIFT_TARGET_AVX2 void
sub_base_u64_avx2(const uint64 *vals, uint32 n, uint64 base, uint64 *out)
{
	const __m256i vb = _mm256_set1_epi64x((int64) base);
	uint32		i = 0;

	for (; i + 4u <= n; i += 4u)
		_mm256_storeu_si256((__m256i *) (out + i),
							_mm256_sub_epi64(_mm256_loadu_si256((const __m256i *) (vals + i)), vb));
	for (; i < n; i++)
		out[i] = vals[i] - base;
}

static SIFT_TARGET_AVX2 void
sub_delta_u64_avx2(const uint64 *vals, uint32 n, uint64 delta_min, uint64 *out)
{
	const __m256i vd = _mm256_set1_epi64x((int64) delta_min);
	uint32		i = 1;

	for (; i + 4u <= n; i += 4u)
	{
		const __m256i cur = _mm256_loadu_si256((const __m256i *) (vals + i));
		const __m256i prev = _mm256_loadu_si256((const __m256i *) (vals + i - 1));

		_mm256_storeu_si256((__m256i *) (out + i - 1), _mm256_sub_epi64(_mm256_sub_epi64(cur, prev), vd));
	}
	for (; i < n; i++)
		out[i - 1u] = (vals[i] - vals[i - 1u]) - delta_min;
}
#elif defined(SIFT_HAVE_NEON)
static void
scan_minmax_nruns_neon(const uint64 *vals, uint32 n, bool is_signed,
					   uint64 *min_out, uint64 *max_out, uint32 *nruns_out)
{
	const uint64 bias_u = is_signed ? UINT64_C(0) : UINT64_C(0x8000000000000000);
	const uint64x2_t bias = vdupq_n_u64(bias_u);
	int64x2_t	vmin = vdupq_n_s64((int64) (vals[0] ^ bias_u));
	int64x2_t	vmax = vmin;
	uint32		nruns = 1;
	uint32		i = 1;
	int64		mn,
				mx;

	for (; i + 2u <= n; i += 2u)
	{
		const uint64x2_t v = vld1q_u64(vals + i);
		const uint64x2_t prev = vld1q_u64(vals + i - 1);
		const uint64x2_t eq = vceqq_u64(v, prev);
		const int64x2_t vb = vreinterpretq_s64_u64(veorq_u64(v, bias));

		nruns += (uint32) ((vgetq_lane_u64(eq, 0) == 0) + (vgetq_lane_u64(eq, 1) == 0));
		vmin = vbslq_s64(vcltq_s64(vb, vmin), vb, vmin);
		vmax = vbslq_s64(vcgtq_s64(vb, vmax), vb, vmax);
	}
	mn = Min(vgetq_lane_s64(vmin, 0), vgetq_lane_s64(vmin, 1));
	mx = Max(vgetq_lane_s64(vmax, 0), vgetq_lane_s64(vmax, 1));
	for (; i < n; i++)
	{
		const int64 vb = (int64) (vals[i] ^ bias_u);

		if (vb < mn)
			mn = vb;
		if (vb > mx)
			mx = vb;
		if (vals[i] != vals[i - 1])
			nruns++;
	}
	*min_out = (uint64) mn ^ bias_u;
	*max_out = (uint64) mx ^ bias_u;
	*nruns_out = nruns;
}

static void
delta_minmax_neon(const uint64 *vals, uint32 n, int64 *dmin_out, int64 *dmax_out)
{
	int64		dmin = (int64) (vals[1] - vals[0]);
	int64		dmax = dmin;
	int64x2_t	vmin = vdupq_n_s64(dmin);
	int64x2_t	vmax = vmin;
	uint32		i = 2;

	for (; i + 2u <= n; i += 2u)
	{
		const int64x2_t d = vreinterpretq_s64_u64(vsubq_u64(vld1q_u64(vals + i), vld1q_u64(vals + i - 1)));

		vmin = vbslq_s64(vcltq_s64(d, vmin), d, vmin);
		vmax = vbslq_s64(vcgtq_s64(d, vmax), d, vmax);
	}
	dmin = Min(dmin, Min(vgetq_lane_s64(vmin, 0), vgetq_lane_s64(vmin, 1)));
	dmax = Max(dmax, Max(vgetq_lane_s64(vmax, 0), vgetq_lane_s64(vmax, 1)));
	for (; i < n; i++)
	{
		const int64 d = (int64) (vals[i] - vals[i - 1]);

		if (d < dmin)
			dmin = d;
		if (d > dmax)
			dmax = d;
	}
	*dmin_out = dmin;
	*dmax_out = dmax;
}

static void
sub_base_u64_neon(const uint64 *vals, uint32 n, uint64 base, uint64 *out)
{
	const uint64x2_t vb = vdupq_n_u64(base);
	uint32		i = 0;

	for (; i + 2u <= n; i += 2u)
		vst1q_u64(out + i, vsubq_u64(vld1q_u64(vals + i), vb));
	for (; i < n; i++)
		out[i] = vals[i] - base;
}

static void
sub_delta_u64_neon(const uint64 *vals, uint32 n, uint64 delta_min, uint64 *out)
{
	const uint64x2_t vd = vdupq_n_u64(delta_min);
	uint32		i = 1;

	for (; i + 2u <= n; i += 2u)
		vst1q_u64(out + i - 1, vsubq_u64(vsubq_u64(vld1q_u64(vals + i), vld1q_u64(vals + i - 1)), vd));
	for (; i < n; i++)
		out[i - 1u] = (vals[i] - vals[i - 1u]) - delta_min;
}
#endif

void
sift_soa_scan_minmax_nruns(const uint64 *vals, uint32 n, bool is_signed,
						   uint64 *min_out, uint64 *max_out, uint32 *nruns_out)
{
#if defined(__x86_64__)
	if (n >= 8u && sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
	{
		scan_minmax_nruns_avx2(vals, n, is_signed, min_out, max_out, nruns_out);
		return;
	}
#elif defined(SIFT_HAVE_NEON)
	if (n >= 4u && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
	{
		scan_minmax_nruns_neon(vals, n, is_signed, min_out, max_out, nruns_out);
		return;
	}
#endif
	{
		uint32		nruns = 1;

		if (is_signed)
		{
			int64		mn = (int64) vals[0],
						mx = (int64) vals[0];

			for (uint32 i = 1; i < n; i++)
			{
				const int64 s = (int64) vals[i];

				if (s < mn)
					mn = s;
				if (s > mx)
					mx = s;
				if (vals[i] != vals[i - 1])
					nruns++;
			}
			*min_out = (uint64) mn;
			*max_out = (uint64) mx;
		}
		else
		{
			uint64		mn = vals[0],
						mx = vals[0];

			for (uint32 i = 1; i < n; i++)
			{
				const uint64 u = vals[i];

				if (u < mn)
					mn = u;
				if (u > mx)
					mx = u;
				if (u != vals[i - 1])
					nruns++;
			}
			*min_out = mn;
			*max_out = mx;
		}
		*nruns_out = nruns;
	}
}

void
sift_soa_delta_minmax(const uint64 *vals, uint32 n, int64 *dmin_out, int64 *dmax_out)
{
#if defined(__x86_64__)
	if (n >= 8u && sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
	{
		delta_minmax_avx2(vals, n, dmin_out, dmax_out);
		return;
	}
#elif defined(SIFT_HAVE_NEON)
	if (n >= 4u && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
	{
		delta_minmax_neon(vals, n, dmin_out, dmax_out);
		return;
	}
#endif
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
		*dmin_out = dmin;
		*dmax_out = dmax;
	}
}

bool
sift_soa_exc_scan(const uint64 *vals, uint32 n, uint64 for_base, uint64 lim,
				  bool is_signed, uint32 max_exc, uint32 *nexc_out, uint64 *extra_bytes_out)
{
#if defined(__x86_64__)
	if (n >= 16u && sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
		return exc_scan_avx2(vals, n, for_base, lim, is_signed, max_exc, nexc_out, extra_bytes_out);
#endif
	{
		uint32		nexc = 0;
		uint32		prev_idx = 0;
		uint64		eb = 0;

		for (uint32 i = 0; i < n; i++)
		{
			if (vals[i] - for_base > lim)
			{
				if (++nexc > max_exc)
					return false;
				eb += soa_varint_len(i - prev_idx) +
					soa_varint_len(is_signed ? sift_zigzag((int64) vals[i]) : vals[i]);
				prev_idx = i;
			}
		}
		*nexc_out = nexc;
		*extra_bytes_out = eb;
		return true;
	}
}

void
sift_soa_sub_base_u64(const uint64 *vals, uint32 n, uint64 base, uint64 *out)
{
#if defined(__x86_64__)
	if (n >= 8u && sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
	{
		sub_base_u64_avx2(vals, n, base, out);
		return;
	}
#elif defined(SIFT_HAVE_NEON)
	if (n >= 4u && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
	{
		sub_base_u64_neon(vals, n, base, out);
		return;
	}
#endif
	for (uint32 i = 0; i < n; i++)
		out[i] = vals[i] - base;
}

void
sift_soa_sub_delta_u64(const uint64 *vals, uint32 n, uint64 delta_min, uint64 *out)
{
#if defined(__x86_64__)
	if (n >= 8u && sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
	{
		sub_delta_u64_avx2(vals, n, delta_min, out);
		return;
	}
#elif defined(SIFT_HAVE_NEON)
	if (n >= 4u && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
	{
		sub_delta_u64_neon(vals, n, delta_min, out);
		return;
	}
#endif
	for (uint32 i = 1; i < n; i++)
		out[i - 1u] = (vals[i] - vals[i - 1u]) - delta_min;
}
