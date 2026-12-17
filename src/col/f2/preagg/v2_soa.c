/*
 * col/f2/preagg/v2_soa.c - PAG2 v8 columnar (SoA) cube block decoder,
 * zone-map block pruner, projected stream reader, and block inspector.
 */
/* check-memory: allow-allocs bounded per-block columnar decode buffers (<= 2048 cells/block) */
#include "core/host.h"

#include "port/pg_crc32c.h"

#include "col/f2/preagg/stats_test.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/span.h"
#include "core/varint.h"

static inline uint32
soa_crc32c(const void *data, size_t len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, data, len);
	FIN_CRC32C(crc);
	return crc;
}

static bool
get_sub_vec(SiftSpan *sp, uint32 n, bool is_signed, uint64 *out)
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

typedef struct SoaStreamEntry
{
	uint8		id;
	uint8		codec;
	uint8		ref_id;
	uint32		off;
	uint32		len;
	uint32		crc;
} SoaStreamEntry;

static bool
unpack_int_meas_vec(SiftSpan *sp, SiftPreaggMeasure *dst, uint32 n, uint64 *v0, bool is_signed, int field)
{
	if (!get_sub_vec(sp, n, is_signed, v0))
		return false;
	for (uint32 i = 0; i < n; i++)
	{
		if (dst[i].count_nonnull == 0)
			continue;
		if (field == 0)
			dst[i].u.i.min_i = (int64) v0[i];
		else if (field == 1)
			dst[i].u.i.max_i = (int64) ((uint64) dst[i].u.i.min_i + v0[i]);
		else if (field == 2)
		{
			dst[i].u.i.sum_lo = (int64) v0[i];
			dst[i].u.i.sum_hi = dst[i].u.i.sum_lo < 0 ? -1 : 0;
		}
		else
			dst[i].u.i.sum_hi = (int64) v0[i];
	}
	return true;
}

static uint8 *
unpack_stream_present(SiftSpan *sp, uint32 n, uint32 *np_out)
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
	if (tag == SIFT_SOA_F8_INT64)
	{
		uint64	   *iv = palloc_array(uint64, n);

		if (!get_sub_vec(sp, n, true, iv))
		{
			pfree(iv);
			return false;
		}
		for (uint32 i = 0; i < n; i++)
			out[i] = (double) (int64) iv[i];
		pfree(iv);
		return true;
	}
	if (tag == SIFT_SOA_F8_RAW)
		return sift_span_try_read_bytes(sp, out, (size_t) n * sizeof(double));
	return false;
}

static bool
unpack_float_meas_payload(SiftSpan *sp, uint32 n, SiftPreaggMeasure *dst)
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
		present = unpack_stream_present(sp, n, &np);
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
		lo_bm = unpack_stream_present(sp, np, &n_lo);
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
			ns_bm = unpack_stream_present(sp, np, &n_ns);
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

static bool
unpack_float_meas_full(SiftSpan *sp, uint32 n, const uint64 *rows, SiftPreaggMeasure *dst)
{
	uint8		mflags;
	uint64	   *cnt = palloc_array(uint64, n);
	uint64	   *flg = palloc_array(uint64, n);
	bool		ok = false;

	memset(dst, 0, (size_t) n * sizeof(SiftPreaggMeasure));
	if (!sift_span_try_read_u8(sp, &mflags))
		goto fail;
	if (!(mflags & SIFT_SOA_MEAS_IS_FLOAT) || !(mflags & SIFT_SOA_MEAS_FLOAT_SOA))
		goto fail;
	if (mflags & SIFT_SOA_MEAS_CNT_ALIAS_ROWS)
	{
		if (rows == NULL)
			goto fail;
		memcpy(cnt, rows, (size_t) n * sizeof(uint64));
	}
	else if (!get_sub_vec(sp, n, false, cnt))
		goto fail;
	if (!get_sub_vec(sp, n, false, flg))
		goto fail;
	for (uint32 i = 0; i < n; i++)
	{
		dst[i].count_nonnull = cnt[i];
		dst[i].flags = (uint32) flg[i];
	}
	if (mflags & SIFT_SOA_MEAS_HAS_SPECIAL)
	{
		uint64	   *spv = palloc_array(uint64, n);

		if (!get_sub_vec(sp, n, false, spv))
		{
			pfree(spv);
			goto fail;
		}
		for (uint32 i = 0; i < n; i++)
			dst[i].special = (uint32) spv[i];
		pfree(spv);
	}
	ok = unpack_float_meas_payload(sp, n, dst);
fail:
	pfree(cnt);
	pfree(flg);
	return ok;
}

static bool
unpack_meas_stream(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
				   uint32 n, int m, const uint64 *rows, SiftPreaggMeasure *dst)
{
	SiftSpan	sp = sift_span_make(data, len);
	uint8		mflags;
	uint64	   *cnt = palloc_array(uint64, n);
	uint64	   *flg = palloc_array(uint64, n);
	bool		ok = false;

	memset(dst, 0, (size_t) n * sizeof(SiftPreaggMeasure));
	if (len == 0)
	{
		const uint32 df = sift_pag_default_meas_flags(cd->meas_kind[m]);

		for (uint32 i = 0; i < n; i++)
			dst[i].flags = df;
		pfree(cnt);
		pfree(flg);
		return true;
	}
	if (!sift_span_try_read_u8(&sp, &mflags))
		goto fail;
	if (mflags & SIFT_SOA_MEAS_CNT_ALIAS_ROWS)
		memcpy(cnt, rows, (size_t) n * sizeof(uint64));
	else if (!get_sub_vec(&sp, n, false, cnt))
		goto fail;
	if (!get_sub_vec(&sp, n, false, flg))
		goto fail;
	for (uint32 i = 0; i < n; i++)
	{
		dst[i].count_nonnull = cnt[i];
		dst[i].flags = (uint32) flg[i];
	}
	if (!(mflags & SIFT_SOA_MEAS_IS_FLOAT))
	{
		uint64	   *v0 = palloc_array(uint64, n);

		if (mflags & SIFT_SOA_MEAS_HAS_SCALE)
		{
			if (!get_sub_vec(&sp, n, false, v0))
			{
				pfree(v0);
				goto fail;
			}
			for (uint32 i = 0; i < n; i++)
				dst[i].scale = (uint32) v0[i];
		}
		if (!unpack_int_meas_vec(&sp, dst, n, v0, true, 0))
		{
			pfree(v0);
			goto fail;
		}
		if (mflags & SIFT_SOA_MEAS_SINGLETON)
		{
			for (uint32 i = 0; i < n; i++)
				if (dst[i].count_nonnull > 0)
				{
					dst[i].u.i.max_i = dst[i].u.i.min_i;
					dst[i].u.i.sum_lo = dst[i].u.i.min_i;
					dst[i].u.i.sum_hi = dst[i].u.i.min_i < 0 ? -1 : 0;
				}
		}
		else if (!unpack_int_meas_vec(&sp, dst, n, v0, false, 1) ||
				 !unpack_int_meas_vec(&sp, dst, n, v0, true, 2) ||
				 ((mflags & SIFT_SOA_MEAS_HAS_SUM_HI) && !unpack_int_meas_vec(&sp, dst, n, v0, true, 3)))
		{
			pfree(v0);
			goto fail;
		}
		pfree(v0);
	}
	else
	{
		if (mflags & SIFT_SOA_MEAS_HAS_SPECIAL)
		{
			uint64	   *spv = palloc_array(uint64, n);

			if (!get_sub_vec(&sp, n, false, spv))
			{
				pfree(spv);
				goto fail;
			}
			for (uint32 i = 0; i < n; i++)
				dst[i].special = (uint32) spv[i];
			pfree(spv);
		}
		if (mflags & SIFT_SOA_MEAS_FLOAT_SOA)
		{
			if (!unpack_float_meas_payload(&sp, n, dst))
				goto fail;
		}
		else
		{
			uint8	   *present = palloc_array(uint8, n);

			if (!sift_soa_get_bitmap(&sp, n, present))
			{
				pfree(present);
				goto fail;
			}
			for (uint32 i = 0; i < n; i++)
			{
				if (!present[i])
					continue;
				if (mflags & SIFT_SOA_MEAS_SINGLETON)
				{
					double		v;

					if (!sift_span_try_read_bytes(&sp, &v, sizeof(v)))
					{
						pfree(present);
						goto fail;
					}
					dst[i].u.f.sum_hi = v;
					dst[i].u.f.sum_lo = 0.0;
					dst[i].u.f.min_f = v;
					dst[i].u.f.max_f = v;
				}
				else if (!sift_span_try_read_bytes(&sp, &dst[i].u.f, sizeof(dst[i].u.f)))
				{
					pfree(present);
					goto fail;
				}
			}
			pfree(present);
		}
	}
	ok = sift_span_empty(sp);
fail:
	pfree(cnt);
	pfree(flg);
	return ok;
}

static bool
unpack_bins_stream(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
				   uint32 n, char *aos_base)
{
	const uint32 csize = sift_pag_cell_size(cd);
	SiftSpan	sp = sift_span_make(data, len);
	uint8	   *present;
	uint32		np = 0;
	uint64	   *bv;

	if (len == 0)
		return true;
	present = unpack_stream_present(&sp, n, &np);
	if (present == NULL)
		return false;
	bv = np > 0 ? palloc_array(uint64, np) : NULL;
	for (int b = 0; b < SIFT_PAG_NBINS; b++)
	{
		if (np > 0 && !get_sub_vec(&sp, np, false, bv))
		{
			pfree(bv);
			pfree(present);
			return false;
		}
		if (np > 0)
		{
			uint32		p = 0;

			for (uint32 i = 0; i < n; i++)
				if (present[i])
				{
					SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);

					((SiftPreaggBins *) sift_pag_bins(cd, grp))->n[b] = (uint32) bv[p++];
				}
		}
	}
	if (bv != NULL)
		pfree(bv);
	pfree(present);
	return sift_span_empty(sp);
}

static bool
unpack_dist_stream(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
				   uint32 n, int slot, char *aos_base)
{
	const uint32 csize = sift_pag_cell_size(cd);
	SiftSpan	sp = sift_span_make(data, len);
	uint8	   *present;
	uint32		np = 0;
	bool		all_inline_i64 = true;
	bool		all_inline_u32 = true;
	uint64	   *modes = NULL,
			   *offs = NULL,
			   *lens = NULL,
			   *cnts = NULL;
	bool		ok = false;

	if (len == 0)
		return true;
	present = unpack_stream_present(&sp, n, &np);
	if (present == NULL)
		return false;
	if (np == 0)
	{
		pfree(present);
		return sift_span_empty(sp);
	}
	modes = palloc_array(uint64, np);
	offs = palloc_array(uint64, np);
	lens = palloc0_array(uint64, np);
	cnts = palloc0_array(uint64, np);
	if (!get_sub_vec(&sp, np, false, modes))
		goto fail;
	for (uint32 p = 0; p < np; p++)
	{
		if (modes[p] != SIFT_PDIST_INLINE_I64)
			all_inline_i64 = false;
		if (modes[p] != SIFT_PDIST_INLINE_U32)
			all_inline_u32 = false;
	}
	if (!get_sub_vec(&sp, np, all_inline_i64, offs))
		goto fail;
	if (!all_inline_i64 && !all_inline_u32 && !get_sub_vec(&sp, np, false, lens))
		goto fail;
	if (!all_inline_u32 && !get_sub_vec(&sp, np, false, cnts))
		goto fail;
	if (!sift_span_empty(sp))
		goto fail;
	{
		uint32		p = 0;

		for (uint32 i = 0; i < n; i++)
		{
			if (!present[i])
				continue;
			SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);
			SiftPreaggDistRef *dr = (SiftPreaggDistRef *) sift_pag_dist(cd, grp, slot);

			dr->mode = (uint8) modes[p];
			dr->off = (uint32) offs[p];
			dr->len = (uint16) lens[p];
			dr->count = all_inline_u32 ? 1u : (uint8) cnts[p];
			p++;
		}
	}
	ok = true;
fail:
	pfree(modes);
	pfree(offs);
	pfree(lens);
	pfree(cnts);
	pfree(present);
	return ok;
}

typedef bool (*SoaCellUnpackFn) (SiftSpan *sp, const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *grp);

static bool
unpack_present_cells(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
					 uint32 n, char *aos_base, SoaCellUnpackFn cell_fn)
{
	const uint32 csize = sift_pag_cell_size(cd);
	SiftSpan	sp = sift_span_make(data, len);
	uint8	   *present;

	if (len == 0)
		return true;
	present = unpack_stream_present(&sp, n, NULL);
	if (present == NULL)
		return false;
	for (uint32 i = 0; i < n; i++)
		if (present[i] && !cell_fn(&sp, cd, (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize)))
		{
			pfree(present);
			return false;
		}
	pfree(present);
	return sift_span_empty(sp);
}

static bool
soa_resolve_stream(const SoaStreamEntry *ent, uint32 nent, const uint8 *payload,
				   uint8 id, const SoaStreamEntry **out, bool *verified);

static bool
soa_ensure_aos_meas(const SiftPreaggCubeDesc *cd, const SoaStreamEntry *ent, uint32 nent,
					const uint8 *payload, bool *verified, uint32 n, int m,
					const uint64 *rows, char *aos_dst, uint32 *decoded_meas_mask)
{
	const uint32 csize = sift_pag_cell_size(cd);
	const SoaStreamEntry *se = NULL;
	SiftPreaggMeasure *marr;

	if ((*decoded_meas_mask & (1u << m)) != 0)
		return true;
	if (!soa_resolve_stream(ent, nent, payload, (uint8) SIFT_SOA_STR_MEAS(m), &se, verified))
		return false;
	marr = palloc_array(SiftPreaggMeasure, n);
	if (!unpack_meas_stream(cd, se != NULL ? payload + se->off : NULL,
							se != NULL ? se->len : 0, n, m, rows, marr))
	{
		pfree(marr);
		return false;
	}
	for (uint32 i = 0; i < n; i++)
	{
		SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_dst + (uint64) i * csize);

		memcpy((SiftPreaggMeasure *) sift_pag_measure(cd, grp, m), &marr[i], sizeof(SiftPreaggMeasure));
	}
	pfree(marr);
	*decoded_meas_mask |= (1u << m);
	return true;
}

static bool
soa_ensure_aos_bins(const SiftPreaggCubeDesc *cd, const SoaStreamEntry *ent, uint32 nent,
					const uint8 *payload, bool *verified, uint32 n,
					char *aos_dst, bool *decoded_bins)
{
	const SoaStreamEntry *se = NULL;

	if (*decoded_bins)
		return true;
	if (!soa_resolve_stream(ent, nent, payload, SIFT_SOA_STR_BINS, &se, verified))
		return false;
	if (se != NULL && !unpack_bins_stream(cd, payload + se->off, se->len, n, aos_dst))
		return false;
	*decoded_bins = true;
	return true;
}

static bool
unpack_fact_stream_soa(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
					   uint32 n, const uint64 *rows, const SoaStreamEntry *ent, uint32 nent,
					   const uint8 *payload, bool *verified, char *aos_base,
					   uint32 *decoded_meas_mask, bool *decoded_bins)
{
	const uint32 csize = sift_pag_cell_size(cd);
	const bool	has_enum = (cd->flags & SIFT_PCUBE_ELEM_ENUM) != 0;
	const bool	has_enum_nn = (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0;
	SiftSpan	sp = sift_span_make(data, len);
	uint8		fact_flags;
	uint64	   *fcnt = NULL;
	bool		ok = false;

	if (len == 0)
		return true;
	if (!sift_span_try_read_u8(&sp, &fact_flags) || (fact_flags & ~SIFT_SOA_FACT_VALID_MASK) != 0)
		return false;
	if ((fact_flags & SIFT_SOA_FACT_HAS_BINS) && cd->bin_meas == 0)
		return false;
	if ((fact_flags & SIFT_SOA_FACT_HAS_ENUM) && !has_enum)
		return false;

	fcnt = palloc_array(uint64, n);
	if (fact_flags & SIFT_SOA_FACT_CNT_ALIAS_ROWS)
		memcpy(fcnt, rows, (size_t) n * sizeof(uint64));
	else if (!get_sub_vec(&sp, n, false, fcnt))
		goto fail;
	for (uint32 i = 0; i < n; i++)
	{
		SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);

		*(uint64 *) sift_pag_fact_count(cd, grp) = fcnt[i];
	}

	if (fact_flags & SIFT_SOA_FACT_HAS_MEAS)
	{
		uint8		fmeas_mode[SIFT_PREAGG_MAX_MEAS];

		for (int m = 0; m < cd->nmeasures; m++)
		{
			if (!sift_span_try_read_u8(&sp, &fmeas_mode[m]) || fmeas_mode[m] > SIFT_SOA_FACT_MODE_FULL)
				goto fail;
			if ((fmeas_mode[m] == SIFT_SOA_FACT_MODE_ALIAS_ELEM || fmeas_mode[m] == SIFT_SOA_FACT_MODE_MIXED) &&
				cd->meas_kind[m] < SIFT_PMEAS_F4)
				goto fail;
		}
		for (int m = 0; m < cd->nmeasures; m++)
		{
			if (fmeas_mode[m] == SIFT_SOA_FACT_MODE_OMIT)
				continue;
			if (fmeas_mode[m] == SIFT_SOA_FACT_MODE_ALIAS_ELEM)
			{
				if (!soa_ensure_aos_meas(cd, ent, nent, payload, verified, n, m, rows, aos_base, decoded_meas_mask))
					goto fail;
				for (uint32 i = 0; i < n; i++)
				{
					SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);

					memcpy((SiftPreaggMeasure *) sift_pag_fact_meas(cd, grp, m),
						   sift_pag_measure(cd, grp, m), sizeof(SiftPreaggMeasure));
				}
			}
			else if (fmeas_mode[m] == SIFT_SOA_FACT_MODE_MIXED)
			{
				uint32		neq = 0;
				uint8	   *eq_bm = unpack_stream_present(&sp, n, &neq);
				uint32		ndiff;
				SiftPreaggMeasure *pms;

				if (eq_bm == NULL || neq == 0 || neq >= n)
				{
					if (eq_bm != NULL)
						pfree(eq_bm);
					goto fail;
				}
				if (!soa_ensure_aos_meas(cd, ent, nent, payload, verified, n, m, rows, aos_base, decoded_meas_mask))
				{
					pfree(eq_bm);
					goto fail;
				}
				ndiff = n - neq;
				pms = palloc_array(SiftPreaggMeasure, ndiff);
				if (!unpack_float_meas_full(&sp, ndiff, NULL, pms))
				{
					pfree(pms);
					pfree(eq_bm);
					goto fail;
				}
				{
					uint32		p = 0;

					for (uint32 i = 0; i < n; i++)
					{
						SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);
						SiftPreaggMeasure *dst = (SiftPreaggMeasure *) sift_pag_fact_meas(cd, grp, m);

						if (eq_bm[i])
							memcpy(dst, sift_pag_measure(cd, grp, m), sizeof(SiftPreaggMeasure));
						else
							memcpy(dst, &pms[p++], sizeof(SiftPreaggMeasure));
					}
				}
				pfree(pms);
				pfree(eq_bm);
			}
			else
			{
				SiftPreaggMeasure *pms = palloc_array(SiftPreaggMeasure, n);

				if (!unpack_float_meas_full(&sp, n, fcnt, pms))
				{
					pfree(pms);
					goto fail;
				}
				for (uint32 i = 0; i < n; i++)
				{
					SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);

					memcpy((SiftPreaggMeasure *) sift_pag_fact_meas(cd, grp, m), &pms[i], sizeof(SiftPreaggMeasure));
				}
				pfree(pms);
			}
		}
	}

	if (fact_flags & SIFT_SOA_FACT_HAS_BINS)
	{
		uint8		fbins_mode;

		if (!sift_span_try_read_u8(&sp, &fbins_mode) || fbins_mode > SIFT_SOA_FACT_MODE_FULL ||
			fbins_mode == SIFT_SOA_FACT_MODE_OMIT)
			goto fail;
		if (fbins_mode == SIFT_SOA_FACT_MODE_ALIAS_ELEM)
		{
			if (!soa_ensure_aos_bins(cd, ent, nent, payload, verified, n, aos_base, decoded_bins))
				goto fail;
			for (uint32 i = 0; i < n; i++)
			{
				SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);

				memcpy((SiftPreaggBins *) sift_pag_fact_bins(cd, grp),
					   sift_pag_bins(cd, grp), sizeof(SiftPreaggBins));
			}
		}
		else if (fbins_mode == SIFT_SOA_FACT_MODE_MIXED)
		{
			uint32		neq = 0;
			uint8	   *eq_bm = unpack_stream_present(&sp, n, &neq);
			uint32		ndiff;
			uint64	   *bv;

			if (eq_bm == NULL || neq == 0 || neq >= n)
			{
				if (eq_bm != NULL)
					pfree(eq_bm);
				goto fail;
			}
			if (!soa_ensure_aos_bins(cd, ent, nent, payload, verified, n, aos_base, decoded_bins))
			{
				pfree(eq_bm);
				goto fail;
			}
			for (uint32 i = 0; i < n; i++)
				if (eq_bm[i])
				{
					SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);

					memcpy((SiftPreaggBins *) sift_pag_fact_bins(cd, grp),
						   sift_pag_bins(cd, grp), sizeof(SiftPreaggBins));
				}
			ndiff = n - neq;
			bv = palloc_array(uint64, ndiff);
			for (int b = 0; b < SIFT_PAG_NBINS; b++)
			{
				uint32		p = 0;

				if (!get_sub_vec(&sp, ndiff, false, bv))
				{
					pfree(bv);
					pfree(eq_bm);
					goto fail;
				}
				for (uint32 i = 0; i < n; i++)
					if (!eq_bm[i])
					{
						SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);

						((SiftPreaggBins *) sift_pag_fact_bins(cd, grp))->n[b] = (uint32) bv[p++];
					}
			}
			pfree(bv);
			pfree(eq_bm);
		}
		else
		{
			uint64	   *bv = palloc_array(uint64, n);

			for (int b = 0; b < SIFT_PAG_NBINS; b++)
			{
				if (!get_sub_vec(&sp, n, false, bv))
				{
					pfree(bv);
					goto fail;
				}
				for (uint32 i = 0; i < n; i++)
				{
					SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);

					((SiftPreaggBins *) sift_pag_fact_bins(cd, grp))->n[b] = (uint32) bv[i];
				}
			}
			pfree(bv);
		}
	}

	if (fact_flags & SIFT_SOA_FACT_HAS_ENUM)
	{
		uint8		slot_mask;
		uint8		nn_eq_cnt_mask = 0;
		uint32		dict_n = 0;
		uint64	   *dict = NULL;
		uint64	   *codes = NULL;
		uint64	   *cnts = NULL;
		uint64	   *nns = NULL;

		if (!sift_span_try_read_u8(&sp, &slot_mask) || slot_mask == 0 || (slot_mask >> SIFT_PAG_ENUM_SLOTS) != 0)
			goto fail;
		if (has_enum_nn && (!sift_span_try_read_u8(&sp, &nn_eq_cnt_mask) || (nn_eq_cnt_mask & ~slot_mask) != 0))
			goto fail;
		if (!sift_span_try_read_varint32(&sp, &dict_n) ||
			(uint64) dict_n > (uint64) n * SIFT_PAG_ENUM_SLOTS ||
			(uint64) dict_n > sp.len / sizeof(uint64))
			goto fail;
		if (dict_n > 0)
		{
			dict = palloc_array(uint64, dict_n);
			if (!sift_span_try_read_bytes(&sp, dict, (size_t) dict_n * sizeof(uint64)))
			{
				pfree(dict);
				goto fail;
			}
		}
		codes = palloc_array(uint64, n);
		cnts = palloc_array(uint64, n);
		if (has_enum_nn)
			nns = palloc_array(uint64, n);
		for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
		{
			if (!(slot_mask & (1u << s)))
				continue;
			if (!get_sub_vec(&sp, n, false, codes) || !get_sub_vec(&sp, n, false, cnts))
			{
				if (nns != NULL)
					pfree(nns);
				pfree(cnts);
				pfree(codes);
				if (dict != NULL)
					pfree(dict);
				goto fail;
			}
			if (has_enum_nn && !(nn_eq_cnt_mask & (1u << s)) && !get_sub_vec(&sp, n, false, nns))
			{
				pfree(nns);
				pfree(cnts);
				pfree(codes);
				if (dict != NULL)
					pfree(dict);
				goto fail;
			}
			for (uint32 i = 0; i < n; i++)
			{
				SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);
				SiftPreaggElemEnum *ee = (SiftPreaggElemEnum *) sift_pag_fact_enum(cd, grp);

				if (codes[i] > dict_n)
				{
					if (nns != NULL)
						pfree(nns);
					pfree(cnts);
					pfree(codes);
					if (dict != NULL)
						pfree(dict);
					goto fail;
				}
				ee->hash[s] = codes[i] > 0 ? dict[codes[i] - 1u] : 0;
				ee->cnt[s] = (uint32) cnts[i];
				if (has_enum_nn)
					((uint32 *) sift_pag_fact_enum_nn(cd, grp))[s] =
						(nn_eq_cnt_mask & (1u << s)) ? (uint32) cnts[i] : (uint32) nns[i];
			}
		}
		if (nns != NULL)
			pfree(nns);
		pfree(cnts);
		pfree(codes);
		if (dict != NULL)
			pfree(dict);
	}
	ok = sift_span_empty(sp);
fail:
	pfree(fcnt);
	return ok;
}

static bool
unpack_fact_stream(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
				   uint32 n, char *aos_base)
{
	return unpack_present_cells(cd, data, len, n, aos_base, sift_pag_unpack_fact_body);
}

static bool
unpack_sketch_stream(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
					 uint32 n, char *aos_base)
{
	return unpack_present_cells(cd, data, len, n, aos_base, sift_pag_unpack_sketch_body);
}

bool
sift_preagg_soa_block_matches(const SiftPreaggCubeDesc *cd,
							  const SiftPreaggSoaBlockMeta *bm,
							  const SiftPreaggReadSpec *spec)
{
	if (spec == NULL || spec->bound_mask == 0)
		return true;
	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftPreaggDimBound *b;
		const bool	uns = sift_pag_dim_unsigned(cd->dim_kind[d]);

		if (!(spec->bound_mask & (1u << d)))
			continue;
		b = &spec->dim_bound[d];
		if (b->require_null)
		{
			if (!(bm->has_null_mask & (1u << d)))
				return false;
			continue;
		}
		if (b->require_nonnull && (bm->all_null_mask & (1u << d)))
			return false;
		if (bm->all_null_mask & (1u << d))
			continue;
		if (b->has_lo && b->has_hi)
		{
			if (uns ? ((uint64) b->lo > (uint64) b->hi) : (b->lo > b->hi))
				return false;
		}
		if (b->has_lo)
		{
			if (uns ? ((uint64) bm->max_key[d] < (uint64) b->lo) : (bm->max_key[d] < b->lo))
				return false;
		}
		if (b->has_hi)
		{
			if (uns ? ((uint64) bm->min_key[d] > (uint64) b->hi) : (bm->min_key[d] > b->hi))
				return false;
		}
		if (b->nspans > 0 && b->span_lo != NULL && b->span_hi != NULL)
		{
			bool		any = false;

			for (uint16 s = 0; s < b->nspans; s++)
			{
				const bool	lo_ok = uns ? ((uint64) bm->max_key[d] >= (uint64) b->span_lo[s]) : (bm->max_key[d] >= b->span_lo[s]);
				const bool	hi_ok = uns ? ((uint64) bm->min_key[d] <= (uint64) b->span_hi[s]) : (bm->min_key[d] <= b->span_hi[s]);

				if (lo_ok && hi_ok)
				{
					any = true;
					break;
				}
			}
			if (!any)
				return false;
		}
	}
	return true;
}

bool
sift_preagg_soa_parse_block_dir(const SiftPreaggCubeDesc *cd, const uint8 *dir_buf, uint32 dir_len,
								uint32 nblocks, uint32 payload_len, SiftPreaggSoaBlockMeta *metas)
{
	SiftSpan	sp_local = sift_span_make(dir_buf, dir_len);
	SiftSpan   *sp = &sp_local;
	for (uint32 b = 0; b < nblocks; b++)
	{
		SiftPreaggSoaBlockMeta *bm = &metas[b];
		uint64		v;

		memset(bm, 0, sizeof(*bm));
		if (!sift_span_try_read_varint32(sp, &bm->ncells) || bm->ncells == 0 ||
			!sift_span_try_read_varint32(sp, &bm->block_off) ||
			!sift_span_try_read_varint32(sp, &bm->block_len) ||
			(uint64) bm->block_off + bm->block_len > payload_len)
			return false;
		if (cd->ndims > 0)
		{
			if (!sift_span_try_read_varint(sp, &v) || (v >> cd->ndims) != 0)
				return false;
			bm->has_null_mask = (uint16) v;
			if (!sift_span_try_read_varint(sp, &v) || (v >> cd->ndims) != 0)
				return false;
			bm->all_null_mask = (uint16) v;
			for (int d = 0; d < cd->ndims; d++)
			{
				const bool	uns = sift_pag_dim_unsigned(cd->dim_kind[d]);
				uint64		delta;

				if (bm->all_null_mask & (1u << d))
					continue;
				if (!sift_span_try_read_varint(sp, &v) || !sift_span_try_read_varint(sp, &delta))
					return false;
				bm->min_key[d] = uns ? (int64) v : sift_unzigzag(v);
				bm->max_key[d] = (int64) ((uint64) bm->min_key[d] + delta);
			}
		}
	}
	return sift_span_empty(*sp);
}

static bool
soa_find_stream(const SoaStreamEntry *ent, uint32 nent, uint8 id, const SoaStreamEntry **out)
{
	for (uint32 i = 0; i < nent; i++)
		if (ent[i].id == id)
		{
			*out = &ent[i];
			return true;
		}
	*out = NULL;
	return false;
}

static bool
soa_resolve_stream(const SoaStreamEntry *ent, uint32 nent, const uint8 *payload,
				   uint8 id, const SoaStreamEntry **out, bool *verified)
{
	const SoaStreamEntry *e = NULL;
	int			hops = 0;

	while (hops++ < 8)
	{
		if (!soa_find_stream(ent, nent, id, &e))
		{
			*out = NULL;
			return true;
		}
		if (e->codec != SIFT_SOA_CODEC_ALIAS)
			break;
		id = e->ref_id;
	}
	if (e == NULL || e->codec == SIFT_SOA_CODEC_ALIAS)
		return false;
	if (e->codec != SIFT_SOA_CODEC_OMIT && e->len > 0)
	{
		const uint32 idx = (uint32) (e - ent);

		if (!verified[idx])
		{
			if (soa_crc32c(payload + e->off, e->len) != e->crc)
				return false;
			verified[idx] = true;
			SIFT_PREAGG_STAT_ADD(stream_bytes_decoded, e->len);
		}
	}
	*out = e;
	return true;
}

static bool
soa_decode_block(const SiftPreaggCubeDesc *cd, const uint8 *blk, uint32 blen, uint32 n,
				 const SiftPreaggReadSpec *spec, char *aos_dst,
				 SiftPreaggSoaGran *soa_dst, uint32 cell_base)
{
	const uint32 csize = sift_pag_cell_size(cd);
	const uint32 nd = sift_pag_cell_ndist(cd);
	SiftSpan	sp = sift_span_make(blk, blen);
	uint32		nent = 0;
	SoaStreamEntry ent[SIFT_SOA_MAX_STREAMS];
	bool		verified[SIFT_SOA_MAX_STREAMS] = {0};
	uint32		cur_off = 0;
	const uint8 *payload;
	uint64	   *rows = NULL;
	uint64	   *flags_vec = NULL;
	uint64	   *tmp_vec = NULL;
	const SoaStreamEntry *se;
	bool		ok = false;

	if (!sift_span_try_read_varint32(&sp, &nent) || nent > SIFT_SOA_MAX_STREAMS)
		return false;
	for (uint32 i = 0; i < nent; i++)
	{
		memset(&ent[i], 0, sizeof(ent[i]));
		if (!sift_span_try_read_u8(&sp, &ent[i].id) || !sift_span_try_read_u8(&sp, &ent[i].codec))
			return false;
		if (ent[i].codec == SIFT_SOA_CODEC_ALIAS)
		{
			if (!sift_span_try_read_u8(&sp, &ent[i].ref_id))
				return false;
		}
		else if (ent[i].codec != SIFT_SOA_CODEC_OMIT)
		{
			if (!sift_span_try_read_varint32(&sp, &ent[i].len) ||
				!sift_span_try_read_bytes(&sp, &ent[i].crc, sizeof(uint32)))
				return false;
			ent[i].off = cur_off;
			if ((uint64) cur_off + ent[i].len > blen)
				return false;
			cur_off += ent[i].len;
		}
	}
	if (cur_off != sp.len)
		return false;
	payload = sp.ptr;

	rows = palloc0_array(uint64, n);
	flags_vec = palloc0_array(uint64, n);
	tmp_vec = palloc_array(uint64, n);

	if (!soa_resolve_stream(ent, nent, payload, SIFT_SOA_STR_ROWS, &se, verified))
		goto fail;
	if (se != NULL && !sift_soa_decode_u64(se->codec, payload + se->off, se->len, n, false, rows))
		goto fail;

	if (!soa_resolve_stream(ent, nent, payload, SIFT_SOA_STR_FLAGS, &se, verified))
		goto fail;
	if (se != NULL && !sift_soa_decode_u64(se->codec, payload + se->off, se->len, n, false, flags_vec))
		goto fail;

	if (aos_dst != NULL)
	{
		memset(aos_dst, 0, (size_t) n * csize);
		for (uint32 i = 0; i < n; i++)
		{
			SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_dst + (uint64) i * csize);

			grp->row_count = rows[i];
			grp->dim_null_mask = (uint16) (flags_vec[i] & 0xFFFFu);
			grp->flags = (uint8) ((flags_vec[i] >> 16) & 0xFFu);
			for (int m = 0; m < cd->nmeasures; m++)
				((SiftPreaggMeasure *) sift_pag_measure(cd, grp, m))->flags = sift_pag_default_meas_flags(cd->meas_kind[m]);
			if (cd->flags & SIFT_PCUBE_PER_FACT)
				for (int m = 0; m < cd->nmeasures; m++)
					((SiftPreaggMeasure *) sift_pag_fact_meas(cd, grp, m))->flags = SIFT_PM_IS_FLOAT;
		}
	}
	if (soa_dst != NULL)
	{
		memcpy(soa_dst->row_count + cell_base, rows, (size_t) n * sizeof(uint64));
		for (uint32 i = 0; i < n; i++)
		{
			const uint16 nm = (uint16) (flags_vec[i] & 0xFFFFu);
			const uint8 gf = (uint8) ((flags_vec[i] >> 16) & 0xFFu);

			if (nm != 0 && soa_dst->dim_null_mask == NULL)
				soa_dst->dim_null_mask = palloc0_array(uint16, soa_dst->ncells);
			if (soa_dst->dim_null_mask != NULL)
				soa_dst->dim_null_mask[cell_base + i] = nm;
			if (gf != 0 && soa_dst->grp_flags == NULL)
				soa_dst->grp_flags = palloc0_array(uint8, soa_dst->ncells);
			if (soa_dst->grp_flags != NULL)
				soa_dst->grp_flags[cell_base + i] = gf;
		}
	}

	for (int d = 0; d < cd->ndims; d++)
	{
		const bool	uns = sift_pag_dim_unsigned(cd->dim_kind[d]);

		if (spec != NULL && !(spec->dim_mask & (1u << d)))
			continue;
		if (!soa_resolve_stream(ent, nent, payload, (uint8) SIFT_SOA_STR_DIM(d), &se, verified))
			goto fail;
		if (se == NULL)
			memset(tmp_vec, 0, (size_t) n * sizeof(uint64));
		else if (!sift_soa_decode_u64(se->codec, payload + se->off, se->len, n, !uns, tmp_vec))
			goto fail;
		if (aos_dst != NULL)
		{
			for (uint32 i = 0; i < n; i++)
			{
				SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_dst + (uint64) i * csize);

				if (!((grp->dim_null_mask >> d) & 1u))
					grp->keys[d] = (int64) tmp_vec[i];
			}
		}
		if (soa_dst != NULL)
		{
			if (sift_preagg_dict_dim(cd->dim_kind[d]))
			{
				for (uint32 i = 0; i < n; i++)
					soa_dst->dim_u32[d][cell_base + i] = (uint32) tmp_vec[i];
			}
			else
			{
				for (uint32 i = 0; i < n; i++)
					soa_dst->dim_i64[d][cell_base + i] = (int64) tmp_vec[i];
			}
		}
	}

	{
		uint32		decoded_meas_mask = 0;
		bool		decoded_bins = false;

		for (int m = 0; m < cd->nmeasures; m++)
		{
			SiftPreaggMeasure *marr;

			if (spec != NULL && !(spec->meas_mask & (1u << m)))
				continue;
			if (!soa_resolve_stream(ent, nent, payload, (uint8) SIFT_SOA_STR_MEAS(m), &se, verified))
				goto fail;
			marr = soa_dst != NULL ? (soa_dst->meas[m] + cell_base) : palloc_array(SiftPreaggMeasure, n);
			if (!unpack_meas_stream(cd, se != NULL ? payload + se->off : NULL,
									se != NULL ? se->len : 0, n, m, rows, marr))
			{
				if (soa_dst == NULL)
					pfree(marr);
				goto fail;
			}
			if (aos_dst != NULL)
			{
				for (uint32 i = 0; i < n; i++)
				{
					SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_dst + (uint64) i * csize);

					memcpy((SiftPreaggMeasure *) sift_pag_measure(cd, grp, m), &marr[i], sizeof(SiftPreaggMeasure));
				}
				decoded_meas_mask |= (1u << m);
			}
			if (soa_dst == NULL)
				pfree(marr);
		}

		if (aos_dst != NULL)
		{
			if (cd->bin_meas != 0 && (spec == NULL || spec->need_bins))
			{
				if (!soa_ensure_aos_bins(cd, ent, nent, payload, verified, n, aos_dst, &decoded_bins))
					goto fail;
			}
			if ((cd->flags & SIFT_PCUBE_PER_FACT) && (spec == NULL || spec->need_fact))
			{
				if (!soa_resolve_stream(ent, nent, payload, SIFT_SOA_STR_FACT, &se, verified))
					goto fail;
				if (se != NULL)
				{
					if (se->codec == SIFT_SOA_CODEC_FACT_SOA)
					{
						if (!unpack_fact_stream_soa(cd, payload + se->off, se->len, n, rows, ent, nent,
													payload, verified, aos_dst, &decoded_meas_mask, &decoded_bins))
							goto fail;
					}
					else if (se->codec == SIFT_SOA_CODEC_RAW)
					{
						if (!unpack_fact_stream(cd, payload + se->off, se->len, n, aos_dst))
							goto fail;
					}
					else
						goto fail;
				}
			}
			if (cd->nsketches > 0 && (spec == NULL || spec->sketch_mask != 0))
			{
				if (!soa_resolve_stream(ent, nent, payload, SIFT_SOA_STR_SKETCH, &se, verified))
					goto fail;
				if (se != NULL && !unpack_sketch_stream(cd, payload + se->off, se->len, n, aos_dst))
					goto fail;
			}
			for (uint32 slot = 0; slot < nd; slot++)
			{
				if (spec != NULL && !(spec->dist_mask & (UINT64_C(1) << slot)))
					continue;
				if (!soa_resolve_stream(ent, nent, payload, (uint8) SIFT_SOA_STR_DIST(slot), &se, verified))
					goto fail;
				if (se != NULL && !unpack_dist_stream(cd, payload + se->off, se->len, n, (int) slot, aos_dst))
					goto fail;
			}
		}
	}

	ok = true;
fail:
	pfree(rows);
	pfree(flags_vec);
	pfree(tmp_vec);
	return ok;
}

bool
sift_preagg_soa_gran_unpack_projected(const SiftPreaggCubeDesc *cd,
									  const void *wire, uint64 wlen,
									  const SiftPreaggReadSpec *spec,
									  void **cells_out,
									  SiftPreaggSoaGran *soa_out,
									  uint32 *ncells_out,
									  bool *pruned_all_out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	SiftSpan	sp = sift_span_make(wire, (size_t) wlen);
	uint8		slice_kind;
	uint32		nblocks = 0,
				total_cells = 0,
				dir_len = 0;
	SiftPreaggSoaBlockMeta *metas;
	bool	   *keep;
	uint32		kept_cells = 0;
	const uint8 *payload;
	uint32		payload_len;
	char	   *aos = NULL;
	uint32		out_pos = 0;
	bool		want_soa = spec != NULL && spec->soa_only && soa_out != NULL;

	if (pruned_all_out != NULL)
		*pruned_all_out = false;
	if (spec != NULL && spec->budget_exceeded != NULL)
		*spec->budget_exceeded = false;
	if (soa_out != NULL)
		memset(soa_out, 0, sizeof(*soa_out));
	if (wlen == 0)
	{
		if (cells_out != NULL)
			*cells_out = NULL;
		*ncells_out = 0;
		return true;
	}
	if (!sift_span_try_read_u8(&sp, &slice_kind))
		return false;
	if (slice_kind == SIFT_SOA_SLICE_ROW)
	{
		if (spec != NULL && spec->max_stored_work > 0.0 && sp.len >= 4096 && (double) sp.len / 64.0 >= spec->max_stored_work)
		{
			if (cells_out != NULL)
				*cells_out = NULL;
			*ncells_out = 0;
			if (spec->budget_exceeded != NULL)
				*spec->budget_exceeded = true;
			return true;
		}
		SIFT_PREAGG_STAT_ADD(blocks_read, 1);
		SIFT_PREAGG_STAT_ADD(stream_bytes_decoded, sp.len);
		return sift_preagg_gran_unpack(cd, sp.ptr, sp.len, cells_out, ncells_out);
	}
	if (slice_kind != SIFT_SOA_SLICE_BLOCKS)
		return false;
	if (!sift_span_try_read_varint32(&sp, &nblocks) || nblocks == 0 ||
		!sift_span_try_read_varint32(&sp, &total_cells) || total_cells == 0 ||
		!sift_span_try_read_varint32(&sp, &dir_len) || dir_len > sp.len)
		return false;
	payload = sp.ptr + dir_len;
	payload_len = (uint32) (sp.len - dir_len);
	{
		SiftSpan	dsp = sift_span_make(sp.ptr, dir_len);

		metas = palloc_array(SiftPreaggSoaBlockMeta, nblocks);
		if (!sift_preagg_soa_parse_block_dir(cd, dsp.ptr, (uint32) dsp.len, nblocks, payload_len, metas))
		{
			pfree(metas);
			return false;
		}
	}
	keep = palloc0_array(bool, nblocks);
	{
#ifdef SIFT_TESTING
		uint32		kept_blocks = 0,
					pruned_blocks = 0;
#endif

		for (uint32 b = 0; b < nblocks; b++)
		{
			if (sift_preagg_soa_block_matches(cd, &metas[b], spec))
			{
				keep[b] = true;
				kept_cells += metas[b].ncells;
#ifdef SIFT_TESTING
				kept_blocks++;
#endif
			}
#ifdef SIFT_TESTING
			else
				pruned_blocks++;
#endif
		}
		if (kept_cells > 0 && spec != NULL && spec->max_stored_work > 0.0 && kept_cells >= 64)
		{
			const double work = (double) kept_cells * spec->cell_work;

			if (work >= spec->max_stored_work)
			{
				pfree(keep);
				pfree(metas);
				if (cells_out != NULL)
					*cells_out = NULL;
				*ncells_out = 0;
				if (spec->budget_exceeded != NULL)
					*spec->budget_exceeded = true;
				return true;
			}
		}
		SIFT_PREAGG_STAT_ADD(blocks_read, kept_blocks);
		SIFT_PREAGG_STAT_ADD(blocks_pruned, pruned_blocks);
	}
	if (kept_cells == 0)
	{
		pfree(keep);
		pfree(metas);
		if (cells_out != NULL)
			*cells_out = NULL;
		*ncells_out = 0;
		if (pruned_all_out != NULL)
			*pruned_all_out = true;
		return true;
	}
	if (want_soa)
	{
		soa_out->ncells = kept_cells;
		soa_out->row_count = palloc_array(uint64, kept_cells);
		soa_out->dim_mask = spec->dim_mask;
		soa_out->meas_mask = spec->meas_mask;
		for (int d = 0; d < cd->ndims; d++)
			if (spec->dim_mask & (1u << d))
			{
				if (sift_preagg_dict_dim(cd->dim_kind[d]))
					soa_out->dim_u32[d] = palloc_array(uint32, kept_cells);
				else
					soa_out->dim_i64[d] = palloc_array(int64, kept_cells);
			}
		for (int m = 0; m < cd->nmeasures; m++)
			if (spec->meas_mask & (1u << m))
				soa_out->meas[m] = palloc_array(SiftPreaggMeasure, kept_cells);
	}
	else
	{
		if (!AllocSizeIsValid((uint64) kept_cells * csize))
		{
			pfree(keep);
			pfree(metas);
			return false;
		}
		aos = palloc((Size) kept_cells * csize);
	}

	for (uint32 b = 0; b < nblocks; b++)
	{
		if (!keep[b])
			continue;
		if (!soa_decode_block(cd, payload + metas[b].block_off, metas[b].block_len, metas[b].ncells,
							  spec, aos != NULL ? (aos + (uint64) out_pos * csize) : NULL,
							  want_soa ? soa_out : NULL, out_pos))
		{
			if (aos != NULL)
				pfree(aos);
			pfree(keep);
			pfree(metas);
			return false;
		}
		out_pos += metas[b].ncells;
	}
	pfree(keep);
	pfree(metas);
	if (cells_out != NULL)
		*cells_out = aos;
	*ncells_out = kept_cells;
	return true;
}

bool
sift_preagg_soa_try_skip(const SiftPreaggCubeDesc *cd, const uint8 *hdr_buf, size_t hdr_len, uint64 wlen,
						 const SiftPreaggReadSpec *spec, uint32 *need_bytes_out, bool *pruned_all_out, bool *budget_exceeded_out)
{
	SiftSpan	sp = sift_span_make(hdr_buf, hdr_len);
	uint8		slice_kind;
	uint32		nblocks = 0, total_cells = 0, dir_len = 0, dir_off, kept_cells = 0, kept_blocks = 0;

	*need_bytes_out = 0; *pruned_all_out = false; *budget_exceeded_out = false;
	if (wlen == 0 || spec == NULL || (spec->max_stored_work <= 0.0 && spec->bound_mask == 0))
		return true;
	if (!sift_span_try_read_u8(&sp, &slice_kind))
		return false;
	if (slice_kind == SIFT_SOA_SLICE_ROW)
	{
		if (spec->max_stored_work > 0.0 && wlen - 1 >= 4096 && (double) (wlen - 1) / 64.0 >= spec->max_stored_work)
		{
			*budget_exceeded_out = true;
			if (spec->budget_work != NULL) *spec->budget_work = (double) (wlen - 1) / 64.0;
			if (spec->budget_all_blocks != NULL) *spec->budget_all_blocks = true;
		}
		return true;
	}
	if (slice_kind != SIFT_SOA_SLICE_BLOCKS || !sift_span_try_read_varint32(&sp, &nblocks) || nblocks == 0 ||
		!sift_span_try_read_varint32(&sp, &total_cells) || total_cells == 0 || !sift_span_try_read_varint32(&sp, &dir_len))
		return false;
	dir_off = (uint32) (sp.ptr - hdr_buf);
	if ((uint64) dir_off + dir_len > wlen)
		return false;
	if (spec->bound_mask == 0)
	{
		const double work = (double) total_cells * spec->cell_work;
		if (spec->max_stored_work > 0.0 && total_cells >= 64 && work >= spec->max_stored_work)
		{
			*budget_exceeded_out = true;
			if (spec->budget_work != NULL) *spec->budget_work = work;
			if (spec->budget_all_blocks != NULL) *spec->budget_all_blocks = true;
		}
		return true;
	}
	if (dir_len > sp.len) { *need_bytes_out = dir_off + dir_len; return true; }
	{
		SiftSpan	dsp = sift_span_make(sp.ptr, dir_len);
		SiftPreaggSoaBlockMeta *metas = palloc_array(SiftPreaggSoaBlockMeta, nblocks);
		if (!sift_preagg_soa_parse_block_dir(cd, dsp.ptr, (uint32) dsp.len, nblocks, (uint32) (wlen - dir_off - dir_len), metas)) { pfree(metas); return false; }
		for (uint32 b = 0; b < nblocks; b++)
			if (sift_preagg_soa_block_matches(cd, &metas[b], spec)) { kept_cells += metas[b].ncells; kept_blocks++; }
		pfree(metas);
	}
	if (kept_cells == 0)
		*pruned_all_out = true;
	else if (spec->max_stored_work > 0.0 && kept_cells >= 64 && (double) kept_cells * spec->cell_work >= spec->max_stored_work)
	{
		*budget_exceeded_out = true;
		if (spec->budget_work != NULL) *spec->budget_work = (double) kept_cells * spec->cell_work;
		if (spec->budget_all_blocks != NULL) *spec->budget_all_blocks = kept_blocks == nblocks;
	}
	return true;
}

bool
sift_preagg_soa_gran_unpack_into(const SiftPreaggCubeDesc *cd,
								 const void *wire, uint64 wlen,
								 SiftPartBuf *cells_buf, uint32 *ncells_out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	void	   *cells = NULL;
	uint32		ncells = 0;

	if (!sift_preagg_soa_gran_unpack_projected(cd, wire, wlen, NULL, &cells, NULL, &ncells, NULL))
		return false;
	if (ncells > 0)
	{
		sift_part_buf_append(cells_buf, cells, (uint64) ncells * csize);
		pfree(cells);
	}
	*ncells_out = ncells;
	return true;
}
