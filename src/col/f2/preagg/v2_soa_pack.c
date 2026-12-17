/*
 * col/f2/preagg/v2_soa_pack.c - PAG2 v8 columnar (SoA) cube block encoder
 * with adaptive 512..2048-cell blocking, zone maps, per-stream codecs,
 * shared stream aliasing, and per-stream CRC32C.
 */
/* check-memory: allow-allocs bounded per-block columnar encode buffers (<= 2048 cells/block) */
#include "core/host.h"

#include "port/pg_crc32c.h"

#include "col/f2/preagg/v2_soa.h"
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

static inline bool
soa_dim_prefers_delta(SiftPreaggDimKind kind)
{
	return kind == SIFT_PDIM_MONTH || sift_preagg_trunc_stride(kind) != 0;
}

bool
sift_preagg_soa_should_use(int ncubes, uint32 ng, uint32 *const *first)
{
	for (int k = 0; k < ncubes; k++)
	{
		if (first[k] == NULL)
			continue;
		for (uint32 g = 0; g < ng; g++)
			if (first[k][g + 1] - first[k][g] >= SIFT_PAG_SOA_MIN_CELLS)
				return true;
	}
	return false;
}

static void
put_sub_vec(SiftPartBuf *out, const uint64 *vals, uint32 n,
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

typedef struct SoaStreamEntry
{
	uint8		id;
	uint8		codec;
	uint8		ref_id;
	uint32		off;
	uint32		len;
	uint32		crc;
} SoaStreamEntry;

typedef struct SoaBlockWriter
{
	SoaStreamEntry ent[SIFT_SOA_MAX_STREAMS];
	uint32		nent;
	SiftPartBuf payload;
} SoaBlockWriter;

static void
bw_add_stream(SoaBlockWriter *bw, uint8 id, uint8 codec, uint8 ref_id, const void *data, uint32 len)
{
	SoaStreamEntry *e = &bw->ent[bw->nent++];

	e->id = id;
	e->codec = codec;
	e->ref_id = ref_id;
	e->off = (uint32) bw->payload.len;
	e->len = len;
	e->crc = (codec != SIFT_SOA_CODEC_OMIT && codec != SIFT_SOA_CODEC_ALIAS && len > 0) ?
		soa_crc32c(data, len) : 0;
	if (len > 0)
		sift_part_buf_append(&bw->payload, data, len);
}

static void
pack_int_meas_vec(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n, uint32 csize,
				  int m, uint64 *v0, int field, bool is_signed, bool try_delta, SiftPartBuf *out)
{
	for (uint32 i = 0; i < n; i++)
	{
		const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);
		const SiftPreaggMeasure *pm = sift_pag_measure(cd, grp, m);

		if (pm->count_nonnull == 0)
			v0[i] = 0;
		else if (field == 0)
			v0[i] = (uint64) pm->u.i.min_i;
		else if (field == 1)
			v0[i] = (uint64) pm->u.i.max_i - (uint64) pm->u.i.min_i;
		else if (field == 2)
			v0[i] = (uint64) pm->u.i.sum_lo;
		else
			v0[i] = (uint64) pm->u.i.sum_hi;
	}
	put_sub_vec(out, v0, n, is_signed, false, try_delta);
}

static inline bool
f8_is_exact_i64(double d, int64 *out)
{
	int64		iv;
	double		back;

	if (!isfinite(d) || d < -4503599627370496.0 || d > 4503599627370496.0)
		return false;
	iv = (int64) d;
	back = (double) iv;
	if (memcmp(&d, &back, sizeof(double)) != 0)
		return false;
	*out = iv;
	return true;
}

static void
pack_f8_vec(const double *vals, uint32 n, SiftPartBuf *out)
{
	const double pos_zero = 0.0;
	bool		all_zero = true;
	bool		all_const = true;
	bool		all_i64 = true;

	for (uint32 i = 0; i < n; i++)
	{
		int64		iv;

		if (all_zero && memcmp(&vals[i], &pos_zero, sizeof(double)) != 0)
			all_zero = false;
		if (all_const && i > 0 && memcmp(&vals[i], &vals[0], sizeof(double)) != 0)
			all_const = false;
		if (all_i64 && !f8_is_exact_i64(vals[i], &iv))
			all_i64 = false;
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
	if (all_i64)
	{
		uint64	   *iv = palloc_array(uint64, n);

		for (uint32 i = 0; i < n; i++)
			iv[i] = (uint64) (int64) vals[i];
		sift_pag_put_u8(out, SIFT_SOA_F8_INT64);
		put_sub_vec(out, iv, n, true, false, true);
		pfree(iv);
		return;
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
pack_float_meas_payload(const SiftPreaggMeasure *pms, uint32 n, SiftPartBuf *out)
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

static void
pack_float_meas_full(const SiftPreaggMeasure *pms, uint32 n, const uint64 *rows, SiftPartBuf *out)
{
	uint64	   *cnt = palloc_array(uint64, n);
	uint64	   *flg = palloc_array(uint64, n);
	uint8		mflags = SIFT_SOA_MEAS_IS_FLOAT | SIFT_SOA_MEAS_FLOAT_SOA;
	bool		all_cnt_eq_rows = (rows != NULL);
	bool		any_special = false;

	for (uint32 i = 0; i < n; i++)
	{
		cnt[i] = pms[i].count_nonnull;
		flg[i] = pms[i].flags;
		if (all_cnt_eq_rows && cnt[i] != rows[i])
			all_cnt_eq_rows = false;
		if (pms[i].special != 0)
			any_special = true;
	}
	if (all_cnt_eq_rows)
		mflags |= SIFT_SOA_MEAS_CNT_ALIAS_ROWS;
	if (any_special)
		mflags |= SIFT_SOA_MEAS_HAS_SPECIAL;
	sift_pag_put_u8(out, mflags);
	if (!all_cnt_eq_rows)
		put_sub_vec(out, cnt, n, false, false, false);
	put_sub_vec(out, flg, n, false, false, false);
	if (any_special)
	{
		uint64	   *spv = palloc_array(uint64, n);

		for (uint32 i = 0; i < n; i++)
			spv[i] = pms[i].special;
		put_sub_vec(out, spv, n, false, false, false);
		pfree(spv);
	}
	pack_float_meas_payload(pms, n, out);
	pfree(cnt);
	pfree(flg);
}

static void
pack_meas_stream(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n, int m,
				 const uint64 *rows, SiftPartBuf *out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	const bool	is_float = cd->meas_kind[m] >= SIFT_PMEAS_F4;
	const bool	is_num64 = cd->meas_kind[m] == SIFT_PMEAS_NUM64;

	if (is_float)
	{
		SiftPreaggMeasure *pms = palloc_array(SiftPreaggMeasure, n);
		bool		any_nondefault = false;

		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggMeasure *pm = sift_pag_measure(cd, sift_pag_group(cd, cells, i), m);

			pms[i] = *pm;
			if (!sift_pag_meas_is_default(pm, cd->meas_kind[m]))
				any_nondefault = true;
		}
		if (any_nondefault)
			pack_float_meas_full(pms, n, rows, out);
		pfree(pms);
		return;
	}
	{
		uint64	   *cnt = palloc_array(uint64, n);
		uint64	   *flg = palloc_array(uint64, n);
		uint8		mflags = 0;
		bool		any_nondefault = false;
		bool		all_cnt_eq_rows = true;
		bool		all_singleton = true;
		bool		any_wide = false;
		bool		any_scale = false;
		uint64	   *v0;

		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);
			const SiftPreaggMeasure *pm = sift_pag_measure(cd, grp, m);

			cnt[i] = pm->count_nonnull;
			flg[i] = pm->flags;
			if (!sift_pag_meas_is_default(pm, cd->meas_kind[m]))
				any_nondefault = true;
			if (cnt[i] != rows[i])
				all_cnt_eq_rows = false;
			if (cnt[i] > 1 || (cnt[i] == 1 && (pm->u.i.min_i != pm->u.i.max_i ||
											   pm->u.i.sum_lo != pm->u.i.min_i ||
											   pm->u.i.sum_hi != (pm->u.i.min_i < 0 ? -1 : 0))))
				all_singleton = false;
			if (cnt[i] > 0 && pm->u.i.sum_hi != (pm->u.i.sum_lo < 0 ? -1 : 0))
				any_wide = true;
			if (is_num64 && pm->scale != 0)
				any_scale = true;
		}
		if (!any_nondefault)
		{
			pfree(cnt);
			pfree(flg);
			return;
		}
		if (all_cnt_eq_rows)
			mflags |= SIFT_SOA_MEAS_CNT_ALIAS_ROWS;
		if (all_singleton)
			mflags |= SIFT_SOA_MEAS_SINGLETON;
		if (any_wide)
			mflags |= SIFT_SOA_MEAS_HAS_SUM_HI;
		if (any_scale)
			mflags |= SIFT_SOA_MEAS_HAS_SCALE;

		sift_pag_put_u8(out, mflags);
		if (!all_cnt_eq_rows)
			put_sub_vec(out, cnt, n, false, false, false);
		put_sub_vec(out, flg, n, false, false, false);

		v0 = palloc_array(uint64, n);
		if (any_scale)
		{
			for (uint32 i = 0; i < n; i++)
			{
				const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);

				v0[i] = sift_pag_measure(cd, grp, m)->scale;
			}
			put_sub_vec(out, v0, n, false, false, false);
		}
		pack_int_meas_vec(cd, cells, n, csize, m, v0, 0, true, true, out);
		if (!all_singleton)
		{
			pack_int_meas_vec(cd, cells, n, csize, m, v0, 1, false, true, out);
			pack_int_meas_vec(cd, cells, n, csize, m, v0, 2, true, true, out);
			if (any_wide)
				pack_int_meas_vec(cd, cells, n, csize, m, v0, 3, true, false, out);
		}
		pfree(v0);
		pfree(cnt);
		pfree(flg);
	}
}

static void
pack_bins_stream(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n, SiftPartBuf *out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	uint8	   *present = palloc0_array(uint8, n);
	uint32		np = 0;

	for (uint32 i = 0; i < n; i++)
	{
		const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);

		if (sift_pag_bins_nonzero(sift_pag_bins(cd, grp)))
		{
			present[i] = 1;
			np++;
		}
	}
	if (np == 0)
	{
		pfree(present);
		return;
	}
	sift_soa_put_bitmap(present, n, out);
	{
		uint64	   *bv = palloc_array(uint64, np);

		for (int b = 0; b < SIFT_PAG_NBINS; b++)
		{
			uint32		p = 0;

			for (uint32 i = 0; i < n; i++)
				if (present[i])
				{
					const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);

					bv[p++] = sift_pag_bins(cd, grp)->n[b];
				}
			put_sub_vec(out, bv, np, false, false, false);
		}
		pfree(bv);
	}
	pfree(present);
}

static void
pack_dist_stream(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n, int slot, SiftPartBuf *out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	uint8	   *present = palloc0_array(uint8, n);
	uint32		np = 0;
	bool		all_inline_i64 = true;
	bool		all_inline_u32 = true;

	for (uint32 i = 0; i < n; i++)
	{
		const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);
		const SiftPreaggDistRef *dr = sift_pag_dist(cd, grp, slot);
		const uint8 mode = dr->mode & SIFT_PDIST_MODE_MASK;

		if (mode != SIFT_PDIST_EMPTY)
		{
			present[i] = 1;
			np++;
			if (mode != SIFT_PDIST_INLINE_I64)
				all_inline_i64 = false;
			if (mode != SIFT_PDIST_INLINE_U32)
				all_inline_u32 = false;
		}
	}
	if (np == 0)
	{
		pfree(present);
		return;
	}
	sift_soa_put_bitmap(present, n, out);
	{
		uint64	   *modes = palloc_array(uint64, np);
		uint64	   *offs = palloc_array(uint64, np);
		uint64	   *lens = palloc_array(uint64, np);
		uint64	   *cnts = palloc_array(uint64, np);
		uint32		p = 0;

		for (uint32 i = 0; i < n; i++)
		{
			if (!present[i])
				continue;
			const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);
			const SiftPreaggDistRef *dr = sift_pag_dist(cd, grp, slot);

			modes[p] = dr->mode & SIFT_PDIST_MODE_MASK;
			offs[p] = all_inline_i64 ? (uint64) (int64) (int32) dr->off : (uint64) dr->off;
			lens[p] = dr->len;
			cnts[p] = dr->count;
			p++;
		}
		put_sub_vec(out, modes, np, false, false, false);
		put_sub_vec(out, offs, np, all_inline_i64, !all_inline_u32, false);
		if (!all_inline_i64 && !all_inline_u32)
			put_sub_vec(out, lens, np, false, false, false);
		if (!all_inline_u32)
			put_sub_vec(out, cnts, np, false, false, false);
		pfree(modes);
		pfree(offs);
		pfree(lens);
		pfree(cnts);
	}
	pfree(present);
}

static uint32
enum_dict_intern(uint64 h, uint64 **dict_p, uint32 *dict_n_p, uint32 *dict_cap_p,
				 uint32 **ht_p, uint32 *ht_cap_p)
{
	uint64	   *dict = *dict_p;
	uint32		dict_n = *dict_n_p;
	uint32	   *ht = *ht_p;
	uint32		mask = *ht_cap_p - 1u;
	uint32		slot = (uint32) sift_fmix64(h) & mask;

	if (h == 0)
		return 0;
	for (;;)
	{
		uint32		code = ht[slot];

		if (code == 0)
			break;
		if (dict[code - 1u] == h)
			return code;
		slot = (slot + 1u) & mask;
	}
	if (dict_n == *dict_cap_p)
	{
		*dict_cap_p *= 2u;
		dict = repalloc_array(dict, uint64, *dict_cap_p);
		*dict_p = dict;
	}
	dict[dict_n++] = h;
	*dict_n_p = dict_n;
	ht[slot] = dict_n;
	if (dict_n * 2u >= *ht_cap_p)
	{
		uint32		new_cap = *ht_cap_p * 2u;
		uint32		new_mask = new_cap - 1u;
		uint32	   *new_ht = palloc0_array(uint32, new_cap);

		for (uint32 c = 1; c <= dict_n; c++)
		{
			uint32		ns = (uint32) sift_fmix64(dict[c - 1u]) & new_mask;

			while (new_ht[ns] != 0)
				ns = (ns + 1u) & new_mask;
			new_ht[ns] = c;
		}
		pfree(ht);
		*ht_p = new_ht;
		*ht_cap_p = new_cap;
	}
	return dict_n;
}

static void
pack_fact_stream(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n,
				 const uint64 *rows, SiftPartBuf *out)
{
	const bool	has_enum = (cd->flags & SIFT_PCUBE_ELEM_ENUM) != 0;
	const bool	has_enum_nn = (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0;
	uint64	   *fcnt = palloc_array(uint64, n);
	uint8		fmeas_mode[SIFT_PREAGG_MAX_MEAS] = {0};
	uint8		fbins_mode = SIFT_SOA_FACT_MODE_OMIT;
	uint8		slot_mask = 0;
	uint8		fact_flags = 0;
	bool		any_fact = false;
	bool		all_cnt_eq_rows = true;

	for (uint32 i = 0; i < n; i++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, i);

		fcnt[i] = *sift_pag_fact_count(cd, grp);
		if (fcnt[i] != 0)
			any_fact = true;
		if (fcnt[i] != rows[i])
			all_cnt_eq_rows = false;
	}
	for (int m = 0; m < cd->nmeasures; m++)
	{
		const bool	can_alias = cd->meas_kind[m] >= SIFT_PMEAS_F4;
		bool		any_nondefault = false;
		uint32		n_eq = 0;

		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, i);
			const SiftPreaggMeasure *fm = sift_pag_fact_meas(cd, grp, m);

			if (!sift_pag_meas_is_default(fm, SIFT_PMEAS_F8))
				any_nondefault = true;
			if (can_alias && memcmp(fm, sift_pag_measure(cd, grp, m), sizeof(SiftPreaggMeasure)) == 0)
				n_eq++;
		}
		if (!any_nondefault)
			fmeas_mode[m] = SIFT_SOA_FACT_MODE_OMIT;
		else if (n_eq == n)
			fmeas_mode[m] = SIFT_SOA_FACT_MODE_ALIAS_ELEM;
		else if (n_eq > 0)
			fmeas_mode[m] = SIFT_SOA_FACT_MODE_MIXED;
		else
			fmeas_mode[m] = SIFT_SOA_FACT_MODE_FULL;
		if (fmeas_mode[m] != SIFT_SOA_FACT_MODE_OMIT)
		{
			fact_flags |= SIFT_SOA_FACT_HAS_MEAS;
			any_fact = true;
		}
	}
	if (cd->bin_meas != 0)
	{
		bool		any_nonzero = false;
		uint32		n_eq = 0;

		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, i);
			const SiftPreaggBins *fb = sift_pag_fact_bins(cd, grp);

			if (sift_pag_bins_nonzero(fb))
				any_nonzero = true;
			if (memcmp(fb, sift_pag_bins(cd, grp), sizeof(SiftPreaggBins)) == 0)
				n_eq++;
		}
		if (!any_nonzero)
			fbins_mode = SIFT_SOA_FACT_MODE_OMIT;
		else if (n_eq == n)
			fbins_mode = SIFT_SOA_FACT_MODE_ALIAS_ELEM;
		else if (n_eq > 0)
			fbins_mode = SIFT_SOA_FACT_MODE_MIXED;
		else
			fbins_mode = SIFT_SOA_FACT_MODE_FULL;
		if (fbins_mode != SIFT_SOA_FACT_MODE_OMIT)
		{
			fact_flags |= SIFT_SOA_FACT_HAS_BINS;
			any_fact = true;
		}
	}
	if (has_enum)
	{
		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, i);
			const SiftPreaggElemEnum *ee = sift_pag_fact_enum(cd, grp);
			const uint32 *nn = has_enum_nn ? sift_pag_fact_enum_nn(cd, grp) : NULL;

			for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
				if (ee->hash[s] != 0 || ee->cnt[s] != 0 || (nn != NULL && nn[s] != 0))
					slot_mask |= (uint8) (1u << s);
		}
		if (slot_mask != 0)
		{
			fact_flags |= SIFT_SOA_FACT_HAS_ENUM;
			any_fact = true;
		}
	}
	if (!any_fact)
	{
		pfree(fcnt);
		return;
	}
	if (all_cnt_eq_rows)
		fact_flags |= SIFT_SOA_FACT_CNT_ALIAS_ROWS;

	sift_pag_put_u8(out, fact_flags);
	if (!all_cnt_eq_rows)
		put_sub_vec(out, fcnt, n, false, false, false);

	if (fact_flags & SIFT_SOA_FACT_HAS_MEAS)
	{
		for (int m = 0; m < cd->nmeasures; m++)
			sift_pag_put_u8(out, fmeas_mode[m]);
		for (int m = 0; m < cd->nmeasures; m++)
		{
			if (fmeas_mode[m] == SIFT_SOA_FACT_MODE_OMIT || fmeas_mode[m] == SIFT_SOA_FACT_MODE_ALIAS_ELEM)
				continue;
			if (fmeas_mode[m] == SIFT_SOA_FACT_MODE_MIXED)
			{
				uint8	   *eq_bm = palloc0_array(uint8, n);
				uint32		ndiff = 0;
				SiftPreaggMeasure *pms;

				for (uint32 i = 0; i < n; i++)
				{
					const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, i);

					if (memcmp(sift_pag_fact_meas(cd, grp, m), sift_pag_measure(cd, grp, m), sizeof(SiftPreaggMeasure)) == 0)
						eq_bm[i] = 1;
					else
						ndiff++;
				}
				sift_soa_put_bitmap(eq_bm, n, out);
				pms = palloc_array(SiftPreaggMeasure, ndiff);
				{
					uint32		p = 0;

					for (uint32 i = 0; i < n; i++)
						if (!eq_bm[i])
							pms[p++] = *sift_pag_fact_meas(cd, sift_pag_group(cd, cells, i), m);
				}
				pack_float_meas_full(pms, ndiff, NULL, out);
				pfree(pms);
				pfree(eq_bm);
			}
			else
			{
				SiftPreaggMeasure *pms = palloc_array(SiftPreaggMeasure, n);

				for (uint32 i = 0; i < n; i++)
					pms[i] = *sift_pag_fact_meas(cd, sift_pag_group(cd, cells, i), m);
				pack_float_meas_full(pms, n, fcnt, out);
				pfree(pms);
			}
		}
	}

	if (fact_flags & SIFT_SOA_FACT_HAS_BINS)
	{
		sift_pag_put_u8(out, fbins_mode);
		if (fbins_mode == SIFT_SOA_FACT_MODE_MIXED)
		{
			uint8	   *eq_bm = palloc0_array(uint8, n);
			uint32		ndiff = 0;
			uint64	   *bv;

			for (uint32 i = 0; i < n; i++)
			{
				const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, i);

				if (memcmp(sift_pag_fact_bins(cd, grp), sift_pag_bins(cd, grp), sizeof(SiftPreaggBins)) == 0)
					eq_bm[i] = 1;
				else
					ndiff++;
			}
			sift_soa_put_bitmap(eq_bm, n, out);
			bv = palloc_array(uint64, ndiff);
			for (int b = 0; b < SIFT_PAG_NBINS; b++)
			{
				uint32		p = 0;

				for (uint32 i = 0; i < n; i++)
					if (!eq_bm[i])
						bv[p++] = sift_pag_fact_bins(cd, sift_pag_group(cd, cells, i))->n[b];
				put_sub_vec(out, bv, ndiff, false, false, false);
			}
			pfree(bv);
			pfree(eq_bm);
		}
		else if (fbins_mode == SIFT_SOA_FACT_MODE_FULL)
		{
			uint64	   *bv = palloc_array(uint64, n);

			for (int b = 0; b < SIFT_PAG_NBINS; b++)
			{
				for (uint32 i = 0; i < n; i++)
					bv[i] = sift_pag_fact_bins(cd, sift_pag_group(cd, cells, i))->n[b];
				put_sub_vec(out, bv, n, false, false, false);
			}
			pfree(bv);
		}
	}

	if (fact_flags & SIFT_SOA_FACT_HAS_ENUM)
	{
		uint32		dict_cap = 16;
		uint32		dict_n = 0;
		uint64	   *dict = palloc_array(uint64, dict_cap);
		uint32		ht_cap = 64;
		uint32	   *ht = palloc0_array(uint32, ht_cap);
		uint64	   *codes[SIFT_PAG_ENUM_SLOTS] = {0};
		uint64	   *cnts[SIFT_PAG_ENUM_SLOTS] = {0};
		uint64	   *nns[SIFT_PAG_ENUM_SLOTS] = {0};
		uint8		nn_eq_cnt_mask = 0;

		for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
		{
			bool		nn_eq = has_enum_nn;

			if (!(slot_mask & (1u << s)))
				continue;
			codes[s] = palloc_array(uint64, n);
			cnts[s] = palloc_array(uint64, n);
			if (has_enum_nn)
				nns[s] = palloc_array(uint64, n);
			for (uint32 i = 0; i < n; i++)
			{
				const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, i);
				const SiftPreaggElemEnum *ee = sift_pag_fact_enum(cd, grp);

				codes[s][i] = enum_dict_intern(ee->hash[s], &dict, &dict_n, &dict_cap, &ht, &ht_cap);
				cnts[s][i] = ee->cnt[s];
				if (has_enum_nn)
				{
					const uint32 nnv = sift_pag_fact_enum_nn(cd, grp)[s];

					nns[s][i] = nnv;
					if (nnv != ee->cnt[s])
						nn_eq = false;
				}
			}
			if (nn_eq)
				nn_eq_cnt_mask |= (uint8) (1u << s);
		}
		sift_pag_put_u8(out, slot_mask);
		if (has_enum_nn)
			sift_pag_put_u8(out, nn_eq_cnt_mask);
		sift_pag_put_varint(out, dict_n);
		if (dict_n > 0)
			sift_part_buf_append(out, dict, (size_t) dict_n * sizeof(uint64));
		for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
		{
			if (!(slot_mask & (1u << s)))
				continue;
			put_sub_vec(out, codes[s], n, false, false, false);
			put_sub_vec(out, cnts[s], n, false, false, false);
			if (has_enum_nn && !(nn_eq_cnt_mask & (1u << s)))
				put_sub_vec(out, nns[s], n, false, false, false);
			pfree(codes[s]);
			pfree(cnts[s]);
			if (nns[s] != NULL)
				pfree(nns[s]);
		}
		pfree(ht);
		pfree(dict);
	}
	pfree(fcnt);
}

static void
pack_sketch_stream(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n, SiftPartBuf *out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	uint8	   *present = palloc0_array(uint8, n);
	uint32		np = 0;

	for (uint32 i = 0; i < n; i++)
	{
		const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);

		for (int s = 0; s < cd->nsketches; s++)
			if (sift_pag_sketch(cd, grp, s)->len != 0)
			{
				present[i] = 1;
				np++;
				break;
			}
	}
	if (np == 0)
	{
		pfree(present);
		return;
	}
	sift_soa_put_bitmap(present, n, out);
	for (uint32 i = 0; i < n; i++)
	{
		uint32		smask = 0;
		const SiftPreaggGroupHdr *grp;

		if (!present[i])
			continue;
		grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);
		for (int s = 0; s < cd->nsketches; s++)
			if (sift_pag_sketch(cd, grp, s)->len != 0)
				smask |= (1u << s);
		sift_pag_put_varint(out, smask);
		for (int s = 0; s < cd->nsketches; s++)
			if (smask & (1u << s))
			{
				const SiftPreaggSketchRef *sr = sift_pag_sketch(cd, grp, s);

				sift_pag_put_varint(out, sr->off);
				sift_pag_put_varint(out, sr->len);
			}
	}
	pfree(present);
}

static void
soa_pack_block(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n,
			   SiftPreaggSoaBlockMeta *meta, SiftPartBuf *out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	const uint32 nd = sift_pag_cell_ndist(cd);
	SoaBlockWriter bw = {0};
	uint64	   *rows = palloc_array(uint64, n);
	uint64	   *flags_vec = palloc_array(uint64, n);
	uint64	   *dim_vecs[SIFT_PREAGG_MAX_DIMS] = {0};
	SiftPartBuf meas_bufs[SIFT_PREAGG_MAX_MEAS] = {{0}};
	SiftPartBuf tmp = {0};

	memset(meta, 0, sizeof(*meta));
	meta->ncells = n;
	meta->all_null_mask = (uint16) ((1u << cd->ndims) - 1u);

	for (uint32 i = 0; i < n; i++)
	{
		const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);

		rows[i] = grp->row_count;
		flags_vec[i] = (uint64) grp->dim_null_mask | ((uint64) grp->flags << 16);
		meta->has_null_mask |= grp->dim_null_mask;
		meta->all_null_mask &= grp->dim_null_mask;
	}

	{
		const uint8 c = sift_soa_encode_u64(rows, n, false, false, false, &tmp);

		bw_add_stream(&bw, SIFT_SOA_STR_ROWS, c, 0, tmp.data, (uint32) tmp.len);
		tmp.len = 0;
	}
	{
		const uint8 c = sift_soa_encode_u64(flags_vec, n, false, false, false, &tmp);

		if (c != SIFT_SOA_CODEC_OMIT)
			bw_add_stream(&bw, SIFT_SOA_STR_FLAGS, c, 0, tmp.data, (uint32) tmp.len);
		tmp.len = 0;
	}

	for (int d = 0; d < cd->ndims; d++)
	{
		const bool	uns = sift_pag_dim_unsigned(cd->dim_kind[d]);
		bool		have_val = false;
		uint8		alias_id = 0;
		bool		aliased = false;

		if (meta->all_null_mask & (1u << d))
			continue;
		dim_vecs[d] = palloc_array(uint64, n);
		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);
			const bool	is_null = ((grp->dim_null_mask >> d) & 1u) != 0;
			const int64 kv = is_null ? 0 : grp->keys[d];

			dim_vecs[d][i] = (uint64) kv;
			if (!is_null)
			{
				if (!have_val)
				{
					meta->min_key[d] = meta->max_key[d] = kv;
					have_val = true;
				}
				else if (uns)
				{
					if ((uint64) kv < (uint64) meta->min_key[d])
						meta->min_key[d] = kv;
					if ((uint64) kv > (uint64) meta->max_key[d])
						meta->max_key[d] = kv;
				}
				else
				{
					if (kv < meta->min_key[d])
						meta->min_key[d] = kv;
					if (kv > meta->max_key[d])
						meta->max_key[d] = kv;
				}
			}
		}
		if (uns && sift_soa_vec_equal_u64(dim_vecs[d], rows, n))
		{
			aliased = true;
			alias_id = SIFT_SOA_STR_ROWS;
		}
		for (int prev = 0; !aliased && prev < d; prev++)
			if (dim_vecs[prev] != NULL &&
				sift_pag_dim_unsigned(cd->dim_kind[prev]) == uns &&
				sift_soa_vec_equal_u64(dim_vecs[d], dim_vecs[prev], n))
			{
				aliased = true;
				alias_id = (uint8) SIFT_SOA_STR_DIM(prev);
			}
		if (aliased)
			bw_add_stream(&bw, (uint8) SIFT_SOA_STR_DIM(d), SIFT_SOA_CODEC_ALIAS, alias_id, NULL, 0);
		else
		{
			const uint8 c = sift_soa_encode_u64(dim_vecs[d], n, !uns,
												soa_dim_prefers_delta(cd->dim_kind[d]), false, &tmp);

			if (c != SIFT_SOA_CODEC_OMIT)
				bw_add_stream(&bw, (uint8) SIFT_SOA_STR_DIM(d), c, 0, tmp.data, (uint32) tmp.len);
			tmp.len = 0;
		}
	}

	for (int m = 0; m < cd->nmeasures; m++)
	{
		bool		aliased = false;
		uint8		alias_id = 0;

		pack_meas_stream(cd, cells, n, m, rows, &meas_bufs[m]);
		if (meas_bufs[m].len == 0)
			continue;
		for (int prev = 0; prev < m; prev++)
			if (meas_bufs[prev].len == meas_bufs[m].len &&
				cd->meas_kind[prev] == cd->meas_kind[m] &&
				memcmp(meas_bufs[prev].data, meas_bufs[m].data, (size_t) meas_bufs[m].len) == 0)
			{
				aliased = true;
				alias_id = (uint8) SIFT_SOA_STR_MEAS(prev);
				break;
			}
		if (aliased)
			bw_add_stream(&bw, (uint8) SIFT_SOA_STR_MEAS(m), SIFT_SOA_CODEC_ALIAS, alias_id, NULL, 0);
		else
			bw_add_stream(&bw, (uint8) SIFT_SOA_STR_MEAS(m), SIFT_SOA_CODEC_RAW, 0,
						  meas_bufs[m].data, (uint32) meas_bufs[m].len);
	}

	if (cd->bin_meas != 0)
	{
		pack_bins_stream(cd, cells, n, &tmp);
		if (tmp.len > 0)
			bw_add_stream(&bw, SIFT_SOA_STR_BINS, SIFT_SOA_CODEC_RAW, 0, tmp.data, (uint32) tmp.len);
		tmp.len = 0;
	}
	if (cd->flags & SIFT_PCUBE_PER_FACT)
	{
		pack_fact_stream(cd, cells, n, rows, &tmp);
		if (tmp.len > 0)
			bw_add_stream(&bw, SIFT_SOA_STR_FACT, SIFT_SOA_CODEC_FACT_SOA, 0, tmp.data, (uint32) tmp.len);
		tmp.len = 0;
	}
	if (cd->nsketches > 0)
	{
		pack_sketch_stream(cd, cells, n, &tmp);
		if (tmp.len > 0)
			bw_add_stream(&bw, SIFT_SOA_STR_SKETCH, SIFT_SOA_CODEC_RAW, 0, tmp.data, (uint32) tmp.len);
		tmp.len = 0;
	}
	for (uint32 slot = 0; slot < nd; slot++)
	{
		pack_dist_stream(cd, cells, n, (int) slot, &tmp);
		if (tmp.len > 0)
			bw_add_stream(&bw, (uint8) SIFT_SOA_STR_DIST(slot), SIFT_SOA_CODEC_RAW, 0, tmp.data, (uint32) tmp.len);
		tmp.len = 0;
	}

	{
		const uint64 start = out->len;

		sift_pag_put_varint(out, bw.nent);
		for (uint32 i = 0; i < bw.nent; i++)
		{
			sift_pag_put_u8(out, bw.ent[i].id);
			sift_pag_put_u8(out, bw.ent[i].codec);
			if (bw.ent[i].codec == SIFT_SOA_CODEC_ALIAS)
				sift_pag_put_u8(out, bw.ent[i].ref_id);
			else if (bw.ent[i].codec != SIFT_SOA_CODEC_OMIT)
			{
				sift_pag_put_varint(out, bw.ent[i].len);
				sift_part_buf_append(out, &bw.ent[i].crc, sizeof(uint32));
			}
		}
		sift_part_buf_append(out, bw.payload.data, bw.payload.len);
		meta->block_len = (uint32) (out->len - start);
	}

	sift_part_buf_free(&bw.payload);
	sift_part_buf_free(&tmp);
	for (int d = 0; d < cd->ndims; d++)
		if (dim_vecs[d] != NULL)
			pfree(dim_vecs[d]);
	for (int m = 0; m < cd->nmeasures; m++)
		sift_part_buf_free(&meas_bufs[m]);
	pfree(rows);
	pfree(flags_vec);
}

void
sift_preagg_soa_gran_pack(const SiftPreaggCubeDesc *cd, const void *cells,
						  uint32 ncells, SiftPartBuf *out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	uint32		est_bpc;
	uint32		target;
	uint32		nblocks = 0;
	uint32		bcap;
	SiftPreaggSoaBlockMeta *metas;
	SiftPartBuf payload = {0};
	SiftPartBuf dir = {0};
	uint32		pos = 0;

	if (ncells == 0)
		return;
	if (ncells < SIFT_PAG_SOA_MIN_CELLS)
	{
		sift_pag_put_u8(out, SIFT_SOA_SLICE_ROW);
		sift_preagg_gran_pack(cd, cells, ncells, out);
		return;
	}
	est_bpc = 4u + (uint32) cd->ndims * 2u + (uint32) cd->nmeasures * 5u +
		(cd->bin_meas != 0 ? 4u : 0u) + (uint32) cd->ndistinct * 4u;
	target = SIFT_PAG_SOA_BLK_TARGET_BYTES / Max(est_bpc, 1u);
	target = Max(SIFT_PAG_SOA_BLK_MIN, Min(SIFT_PAG_SOA_BLK_MAX, target));
	bcap = (ncells + SIFT_PAG_SOA_BLK_MIN - 1u) / SIFT_PAG_SOA_BLK_MIN + 1u;
	metas = palloc_array(SiftPreaggSoaBlockMeta, bcap);

	while (pos < ncells)
	{
		uint32		rem = ncells - pos;
		uint32		take = rem <= SIFT_PAG_SOA_BLK_MAX && rem <= target + SIFT_PAG_SOA_BLK_MIN / 2u ?
			rem : Min(rem, target);
		SiftPreaggSoaBlockMeta *bm;

		if (nblocks == bcap)
		{
			bcap *= 2u;
			metas = repalloc_array(metas, SiftPreaggSoaBlockMeta, bcap);
		}
		bm = &metas[nblocks++];
		soa_pack_block(cd, (const char *) cells + (uint64) pos * csize, take, bm, &payload);
		bm->block_off = (uint32) (payload.len - bm->block_len);
		pos += take;
	}

	for (uint32 b = 0; b < nblocks; b++)
	{
		const SiftPreaggSoaBlockMeta *bm = &metas[b];

		sift_pag_put_varint(&dir, bm->ncells);
		sift_pag_put_varint(&dir, bm->block_off);
		sift_pag_put_varint(&dir, bm->block_len);
		if (cd->ndims > 0)
		{
			sift_pag_put_varint(&dir, bm->has_null_mask);
			sift_pag_put_varint(&dir, bm->all_null_mask);
			for (int d = 0; d < cd->ndims; d++)
			{
				const bool	uns = sift_pag_dim_unsigned(cd->dim_kind[d]);

				if (bm->all_null_mask & (1u << d))
					continue;
				if (uns)
				{
					sift_pag_put_varint(&dir, (uint64) bm->min_key[d]);
					sift_pag_put_varint(&dir, (uint64) bm->max_key[d] - (uint64) bm->min_key[d]);
				}
				else
				{
					sift_pag_put_varint(&dir, sift_zigzag(bm->min_key[d]));
					sift_pag_put_varint(&dir, (uint64) bm->max_key[d] - (uint64) bm->min_key[d]);
				}
			}
		}
	}

	sift_pag_put_u8(out, SIFT_SOA_SLICE_BLOCKS);
	sift_pag_put_varint(out, nblocks);
	sift_pag_put_varint(out, ncells);
	sift_pag_put_varint(out, dir.len);
	sift_part_buf_append(out, dir.data, dir.len);
	sift_part_buf_append(out, payload.data, payload.len);

	sift_part_buf_free(&dir);
	sift_part_buf_free(&payload);
	pfree(metas);
}

void
sift_preagg_soa_cube_pack(const SiftPreaggCubeDesc *cd, uint32 ng,
						  const uint32 *first, const SiftPartBuf *cells,
						  uint32 *wdir, SiftPartBuf *packed)
{
	sift_pag_pack_cube_granules(cd, ng, first, cells, wdir, packed, sift_preagg_soa_gran_pack);
}

bool
sift_preagg_soa_gran_inspect(const SiftPreaggCubeDesc *cd,
							 const void *wire, uint64 wlen,
							 uint32 *nblocks_out, uint32 *ncells_out,
							 uint64 *soa_bytes_out, uint64 *row_bytes_out)
{
	SiftSpan	sp = sift_span_make(wire, (size_t) wlen);
	uint8		slice_kind;
	uint32		nblocks = 0,
				ncells = 0;

	if (wlen == 0)
		return true;
	if (!sift_span_try_read_u8(&sp, &slice_kind))
		return false;
	if (slice_kind == SIFT_SOA_SLICE_ROW)
	{
		if (!sift_span_try_read_varint32(&sp, &ncells))
			return false;
		if (nblocks_out != NULL)
			*nblocks_out += 1;
		if (ncells_out != NULL)
			*ncells_out += ncells;
		if (row_bytes_out != NULL)
			*row_bytes_out += wlen;
		return true;
	}
	if (slice_kind != SIFT_SOA_SLICE_BLOCKS)
		return false;
	if (!sift_span_try_read_varint32(&sp, &nblocks) || !sift_span_try_read_varint32(&sp, &ncells))
		return false;
	if (nblocks_out != NULL)
		*nblocks_out += nblocks;
	if (ncells_out != NULL)
		*ncells_out += ncells;
	if (soa_bytes_out != NULL)
		*soa_bytes_out += wlen;
	(void) cd;
	return true;
}

void *
sift_preagg_v2_assemble(int ncubes, const SiftPreaggCubeDesc *cube,
						const SiftPreaggSketchSpec (*sketches)[SIFT_PREAGG_MAX_SKETCHES], uint32 ng, uint32 flags,
						uint32 *const *first, const SiftPartBuf *cells, const SiftPartBuf *dist, uint64 *len)
{
	SiftPartBuf out = {0};
	SiftPartBuf packed[SIFT_PREAGG_MAX_CUBES] = {{0}};
	uint32	   *wdir[SIFT_PREAGG_MAX_CUBES] = {0};
	SiftPreaggSecHdr hdr = {.magic = SIFT_PREAGG_MAGIC,.version = SIFT_PREAGG_VERSION,.ncubes = (uint16) ncubes,.ngranules = ng,.flags = flags};
	SiftPreaggCubeDesc cd[SIFT_PREAGG_MAX_CUBES];
	uint64		at = sizeof(hdr) + (uint64) ncubes * sizeof(SiftPreaggCubeDesc);
	const bool	use_soa = sift_preagg_soa_should_use(ncubes, ng, first);

	hdr.cubes_off = sizeof(hdr);
	for (int k = 0; k < ncubes; k++)
	{
		cd[k] = cube[k];
		wdir[k] = palloc_array(uint32, (Size) ng + 1);
		if (use_soa)
			sift_preagg_soa_cube_pack(&cd[k], ng, first[k], &cells[k], wdir[k], &packed[k]);
		else
			sift_preagg_cube_pack(&cd[k], ng, first[k], &cells[k], wdir[k], &packed[k]);
		SIFT_INVARIANT(at <= PG_UINT32_MAX, "preagg granule directory offset fits 32 bits");
		cd[k].gran_dir_off = (uint32) at;
		at += MAXALIGN(((uint64) ng + 1) * sizeof(uint32));
		if (cd[k].nsketches != 0)
			hdr.version = SIFT_PREAGG_SKETCH_VERSION;
		at += cd[k].nsketches * sizeof(SiftPreaggSketchSpec);
		cd[k].cells_off = at;
		at += MAXALIGN(packed[k].len);
	}
	SIFT_INVARIANT(dist->len <= PG_UINT32_MAX, "preagg distinct stream fits 32 bits");
	if (flags & SIFT_PAG_HAS_PACKED_DIST)
		hdr.version = SIFT_PREAGG_PACKED_VERSION;
	if (use_soa)
		hdr.version = SIFT_PREAGG_SOA_VERSION;
	hdr.dist_off = dist->len > 0 ? at : 0;
	sift_part_buf_reserve(&out, at + dist->len);
	sift_part_buf_append(&out, &hdr, sizeof(hdr));
	sift_part_buf_append(&out, cd, (uint64) ncubes * sizeof(SiftPreaggCubeDesc));
	for (int k = 0; k < ncubes; k++)
	{
		sift_part_buf_append(&out, wdir[k], ((uint64) ng + 1) * sizeof(uint32));
		sift_part_buf_pad8(&out);
		if (cd[k].nsketches != 0)
			sift_part_buf_append(&out, sketches[k], cd[k].nsketches * sizeof(SiftPreaggSketchSpec));
		sift_part_buf_append(&out, packed[k].data, packed[k].len);
		sift_part_buf_pad8(&out);
		sift_part_buf_free(&packed[k]);
		pfree(wdir[k]);
	}
	SIFT_INVARIANT(out.len == at, "preagg section offset matches written bytes");
	sift_part_buf_append(&out, dist->data, dist->len);
	*len = out.len;
	return out.data;
}
