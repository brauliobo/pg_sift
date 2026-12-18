/*
 * col/f2/preagg/v2_soa_float.c - Columnar float measures of PAG2 v8 SoA blocks: sums, compensation terms and extrema as
 * float8 vectors (omitted, constant, exact int64 or raw), singleton cells elided, IEEE-754 bits kept exactly.
 */
/* check-memory: allow-allocs bounded per-block columnar float buffers (<= 2048 cells/block) */
#include "core/host.h"

#include "col/f2/preagg/v2_soa_int.h"

#include <math.h>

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
			sift_soa_put_sub_vec(out, iv, n, true, false, true);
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
		sift_soa_put_sub_vec(out, spv, n, false, false, false);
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
