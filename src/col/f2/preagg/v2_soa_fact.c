/*
 * col/f2/preagg/v2_soa_fact.c - Columnar per-fact streams of PAG2 v8 SoA blocks: fact counts aliased to rows, fact
 * measures and bins aliased to the element ones (whole or by bitmap), and a per-block enum hash dictionary.
 */
/* check-memory: allow-allocs bounded per-block columnar fact buffers (<= 2048 cells/block) */
#include "core/host.h"

#include "col/f2/preagg/v2_soa_int.h"
#include "core/bounds.h"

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

#define FACT_BINS (-1)

static bool
fact_is_elem(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int m)
{
	if (m == FACT_BINS)
		return memcmp(sift_pag_fact_bins(cd, grp), sift_pag_bins(cd, grp), sizeof(SiftPreaggBins)) == 0;
	return memcmp(sift_pag_fact_meas(cd, grp, m), sift_pag_measure(cd, grp, m), sizeof(SiftPreaggMeasure)) == 0;
}

static uint8
fact_alias_mode(bool any_value, uint32 n_eq, uint32 n)
{
	if (!any_value)
		return SIFT_SOA_FACT_MODE_OMIT;
	return n_eq == n ? SIFT_SOA_FACT_MODE_ALIAS_ELEM : n_eq > 0 ? SIFT_SOA_FACT_MODE_MIXED : SIFT_SOA_FACT_MODE_FULL;
}

static uint8 *
put_elem_alias_mask(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n, int m, uint32 *ndiff, SiftPartBuf *out)
{
	uint8	   *eq_bm = palloc0_array(uint8, n);

	*ndiff = 0;
	for (uint32 i = 0; i < n; i++)
	{
		if (fact_is_elem(cd, sift_pag_group(cd, cells, i), m))
			eq_bm[i] = 1;
		else
			(*ndiff)++;
	}
	sift_soa_put_bitmap(eq_bm, n, out);
	return eq_bm;
}

void
sift_soa_pack_fact_columns(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n,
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

	sift_phase_visit(sift_resource_id(col_preagg_soa_codec, pack_fact_cols_visits, count));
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

			if (!sift_pag_meas_is_default(sift_pag_fact_meas(cd, grp, m), SIFT_PMEAS_F8))
				any_nondefault = true;
			if (can_alias && fact_is_elem(cd, grp, m))
				n_eq++;
		}
		fmeas_mode[m] = fact_alias_mode(any_nondefault, n_eq, n);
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

			if (sift_pag_bins_nonzero(sift_pag_fact_bins(cd, grp)))
				any_nonzero = true;
			if (fact_is_elem(cd, grp, FACT_BINS))
				n_eq++;
		}
		fbins_mode = fact_alias_mode(any_nonzero, n_eq, n);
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

			for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
				if (ee->hash[s] != 0 || ee->cnt[s] != 0 || (has_enum_nn && sift_pag_fact_enum_nn(cd, grp)[s] != 0))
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
		sift_soa_put_sub_vec(out, fcnt, n, false, false, false);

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
				uint32		ndiff;
				uint8	   *eq_bm = put_elem_alias_mask(cd, cells, n, m, &ndiff, out);
				SiftPreaggMeasure *pms;

				pms = palloc_array(SiftPreaggMeasure, ndiff);
				{
					uint32		p = 0;

					for (uint32 i = 0; i < n; i++)
						if (!eq_bm[i])
							pms[p++] = *sift_pag_fact_meas(cd, sift_pag_group(cd, cells, i), m);
				}
				sift_soa_pack_float_meas(pms, ndiff, NULL, out);
				pfree(pms);
				pfree(eq_bm);
			}
			else
			{
				SiftPreaggMeasure *pms = palloc_array(SiftPreaggMeasure, n);

				for (uint32 i = 0; i < n; i++)
					pms[i] = *sift_pag_fact_meas(cd, sift_pag_group(cd, cells, i), m);
				sift_soa_pack_float_meas(pms, n, fcnt, out);
				pfree(pms);
			}
		}
	}

	if (fact_flags & SIFT_SOA_FACT_HAS_BINS)
	{
		int			elide_b = -1;

		if (fbins_mode == SIFT_SOA_FACT_MODE_FULL)
		{
			bool		sum_eq_fcnt = true;
			uint32		bmin[SIFT_PAG_NBINS];
			uint32		bmax[SIFT_PAG_NBINS] = {0};

			for (int b = 0; b < SIFT_PAG_NBINS; b++)
				bmin[b] = UINT32_MAX;
			for (uint32 i = 0; i < n; i++)
			{
				const SiftPreaggBins *bs = sift_pag_fact_bins(cd, sift_pag_group(cd, cells, i));

				if (!sift_soa_bins_track_elide(bs, fcnt[i], bmin, bmax))
				{
					sum_eq_fcnt = false;
					break;
				}
			}
			if (sum_eq_fcnt)
				elide_b = sift_soa_bins_pick_elide(bmin, bmax);
		}
		sift_pag_put_u8(out, (uint8) (fbins_mode | (elide_b >= 0 ? ((elide_b + 1) << 4) : 0)));
		if (fbins_mode == SIFT_SOA_FACT_MODE_MIXED)
		{
			uint32		ndiff;
			uint8	   *eq_bm = put_elem_alias_mask(cd, cells, n, FACT_BINS, &ndiff, out);
			uint64	   *bv = palloc_array(uint64, ndiff);

			for (int b = 0; b < SIFT_PAG_NBINS; b++)
			{
				uint32		p = 0;

				for (uint32 i = 0; i < n; i++)
					if (!eq_bm[i])
						bv[p++] = sift_pag_fact_bins(cd, sift_pag_group(cd, cells, i))->n[b];
				sift_soa_put_sub_vec(out, bv, ndiff, false, false, false);
			}
			pfree(bv);
			pfree(eq_bm);
		}
		else if (fbins_mode == SIFT_SOA_FACT_MODE_FULL)
		{
			uint64	   *bv = palloc_array(uint64, n);

			for (int b = 0; b < SIFT_PAG_NBINS; b++)
			{
				if (b == elide_b)
					continue;
				for (uint32 i = 0; i < n; i++)
					bv[i] = sift_pag_fact_bins(cd, sift_pag_group(cd, cells, i))->n[b];
				sift_soa_put_sub_vec(out, bv, n, false, false, false);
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
			if (!(slot_mask & (1u << s)))
				continue;
			codes[s] = palloc_array(uint64, n);
			cnts[s] = palloc_array(uint64, n);
			if (has_enum_nn)
			{
				nns[s] = palloc_array(uint64, n);
				nn_eq_cnt_mask |= (uint8) (1u << s);
			}
		}
		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, i);
			const SiftPreaggElemEnum *ee = sift_pag_fact_enum(cd, grp);
			const uint32 *nn = has_enum_nn ? sift_pag_fact_enum_nn(cd, grp) : NULL;

			for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
			{
				if (!(slot_mask & (1u << s)))
					continue;
				codes[s][i] = enum_dict_intern(ee->hash[s], &dict, &dict_n, &dict_cap, &ht, &ht_cap);
				cnts[s][i] = ee->cnt[s];
				if (has_enum_nn)
				{
					nns[s][i] = nn[s];
					if (nn[s] != ee->cnt[s])
						nn_eq_cnt_mask &= (uint8) ~(1u << s);
				}
			}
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
			sift_soa_put_sub_vec(out, codes[s], n, false, false, false);
			sift_soa_put_sub_vec(out, cnts[s], n, false, false, false);
			if (has_enum_nn && !(nn_eq_cnt_mask & (1u << s)))
				sift_soa_put_sub_vec(out, nns[s], n, false, false, false);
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

static uint8 *
get_elem_alias_mask(SiftSpan *sp, uint32 n, uint32 *ndiff)
{
	uint32		neq = 0;
	uint8	   *eq_bm = sift_soa_get_present(sp, n, &neq);

	if (eq_bm != NULL && (neq == 0 || neq >= n))
	{
		pfree(eq_bm);
		return NULL;
	}
	*ndiff = n - neq;
	return eq_bm;
}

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
	if (!sift_soa_resolve_stream(ent, nent, payload, (uint8) SIFT_SOA_STR_MEAS(m), &se, verified))
		return false;
	marr = palloc_array(SiftPreaggMeasure, n);
	if (!sift_soa_unpack_meas_stream(cd, se != NULL ? payload + se->off : NULL,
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

bool
sift_soa_unpack_fact_columns(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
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

	sift_phase_visit(sift_resource_id(col_preagg_soa_codec, unpack_fact_cols_visits, count));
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
	else if (!sift_soa_get_sub_vec(&sp, n, false, fcnt))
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
				uint32		ndiff;
				uint8	   *eq_bm = get_elem_alias_mask(&sp, n, &ndiff);
				SiftPreaggMeasure *pms;

				if (eq_bm == NULL)
					goto fail;
				if (!soa_ensure_aos_meas(cd, ent, nent, payload, verified, n, m, rows, aos_base, decoded_meas_mask))
				{
					pfree(eq_bm);
					goto fail;
				}
				pms = palloc_array(SiftPreaggMeasure, ndiff);
				if (!sift_soa_unpack_float_meas(&sp, ndiff, NULL, pms))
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

				if (!sift_soa_unpack_float_meas(&sp, n, fcnt, pms))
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
		int			elide_b = -1;

		if (!sift_span_try_read_u8(&sp, &fbins_mode))
			goto fail;
		if ((fbins_mode >> 4) != 0)
		{
			elide_b = (int) (fbins_mode >> 4) - 1;
			fbins_mode &= 0x0Fu;
			if (fbins_mode != SIFT_SOA_FACT_MODE_FULL || elide_b >= SIFT_PAG_NBINS)
				goto fail;
		}
		if (fbins_mode > SIFT_SOA_FACT_MODE_FULL || fbins_mode == SIFT_SOA_FACT_MODE_OMIT)
			goto fail;
		if (fbins_mode == SIFT_SOA_FACT_MODE_ALIAS_ELEM)
		{
			if (!sift_soa_ensure_aos_bins(cd, ent, nent, payload, verified, n, aos_base, decoded_bins))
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
			uint32		ndiff;
			uint8	   *eq_bm = get_elem_alias_mask(&sp, n, &ndiff);
			uint64	   *bv;

			if (eq_bm == NULL)
				goto fail;
			if (!sift_soa_ensure_aos_bins(cd, ent, nent, payload, verified, n, aos_base, decoded_bins))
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
			bv = palloc_array(uint64, ndiff);
			for (int b = 0; b < SIFT_PAG_NBINS; b++)
			{
				uint32		p = 0;

				if (!sift_soa_get_sub_vec(&sp, ndiff, false, bv))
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
				if (b == elide_b)
					continue;
				if (!sift_soa_get_sub_vec(&sp, n, false, bv))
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
			if (elide_b >= 0)
			{
				for (uint32 i = 0; i < n; i++)
				{
					SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);
					SiftPreaggBins *bs = (SiftPreaggBins *) sift_pag_fact_bins(cd, grp);
					uint64		sum = 0;

					for (int b = 0; b < SIFT_PAG_NBINS; b++)
						if (b != elide_b)
							sum += bs->n[b];
					if (sum > fcnt[i] || fcnt[i] - sum > UINT32_MAX)
					{
						pfree(bv);
						goto fail;
					}
					bs->n[elide_b] = (uint32) (fcnt[i] - sum);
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
			if (!sift_soa_get_sub_vec(&sp, n, false, codes) || !sift_soa_get_sub_vec(&sp, n, false, cnts))
			{
				if (nns != NULL)
					pfree(nns);
				pfree(cnts);
				pfree(codes);
				if (dict != NULL)
					pfree(dict);
				goto fail;
			}
			if (has_enum_nn && !(nn_eq_cnt_mask & (1u << s)) && !sift_soa_get_sub_vec(&sp, n, false, nns))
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
