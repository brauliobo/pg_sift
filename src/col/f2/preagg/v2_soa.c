/*
 * col/f2/preagg/v2_soa.c - PAG2 v8 columnar (SoA) cube block decoder,
 * projected stream reader, and block inspector.
 */
/* check-memory: allow-allocs bounded per-block columnar decode buffers (<= 2048 cells/block) */
#include "core/host.h"

#include "port/pg_crc32c.h"

#include "col/f2/preagg/stats_test.h"
#include "col/f2/preagg/v2_soa_int.h"
#include "core/bounds.h"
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
unpack_int_meas_vec(SiftSpan *sp, SiftPreaggMeasure *dst, uint32 n, uint64 *v0, bool is_signed, int field)
{
	if (!sift_soa_get_sub_vec(sp, n, is_signed, v0))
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

bool
sift_soa_unpack_meas_stream(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
							uint32 n, int m, const uint64 *rows, SiftPreaggMeasure *dst)
{
	SiftSpan	sp = sift_span_make(data, len);
	uint8		mflags;

	memset(dst, 0, (size_t) n * sizeof(SiftPreaggMeasure));
	if (len == 0)
	{
		const uint32 df = sift_pag_default_meas_flags(cd->meas_kind[m]);

		for (uint32 i = 0; i < n; i++)
			dst[i].flags = df;
		return true;
	}
	if (!sift_soa_get_meas_head(&sp, n, rows, &mflags, dst))
		return false;
	if (!(mflags & SIFT_SOA_MEAS_IS_FLOAT))
	{
		uint64	   *v0 = palloc_array(uint64, n);

		if (mflags & SIFT_SOA_MEAS_HAS_SCALE)
		{
			if (!sift_soa_get_sub_vec(&sp, n, false, v0))
			{
				pfree(v0);
				return false;
			}
			for (uint32 i = 0; i < n; i++)
				dst[i].scale = (uint32) v0[i];
		}
		if (!unpack_int_meas_vec(&sp, dst, n, v0, true, 0))
		{
			pfree(v0);
			return false;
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
			return false;
		}
		pfree(v0);
	}
	else
	{
		if (mflags & SIFT_SOA_MEAS_HAS_SPECIAL)
		{
			uint64	   *spv = palloc_array(uint64, n);

			if (!sift_soa_get_sub_vec(&sp, n, false, spv))
			{
				pfree(spv);
				return false;
			}
			for (uint32 i = 0; i < n; i++)
				dst[i].special = (uint32) spv[i];
			pfree(spv);
		}
		if (mflags & SIFT_SOA_MEAS_FLOAT_SOA)
		{
			if (!sift_soa_unpack_float_payload(&sp, n, dst))
				return false;
		}
		else
		{
			uint8	   *present = palloc_array(uint8, n);

			if (!sift_soa_get_bitmap(&sp, n, present))
			{
				pfree(present);
				return false;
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
						return false;
					}
					dst[i].u.f.sum_hi = v;
					dst[i].u.f.sum_lo = 0.0;
					dst[i].u.f.min_f = v;
					dst[i].u.f.max_f = v;
				}
				else if (!sift_span_try_read_bytes(&sp, &dst[i].u.f, sizeof(dst[i].u.f)))
				{
					pfree(present);
					return false;
				}
			}
			pfree(present);
		}
	}
	return sift_span_empty(sp);
}

static bool
unpack_bins_stream(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
				   uint8 codec, uint32 n, char *aos_base)
{
	const uint32 csize = sift_pag_cell_size(cd);
	SiftSpan	sp = sift_span_make(data, len);
	uint8	   *present;
	uint32		np = 0;
	uint64	   *bv;
	int			elide_b = -1;

	sift_phase_visit(sift_resource_id(col_preagg_soa_codec, unpack_bins_visits, count));
	if (len == 0)
		return true;
	if (codec == SIFT_SOA_CODEC_BINS_ELIDE)
	{
		uint8		tag;

		if (!sift_span_try_read_u8(&sp, &tag) || tag >= SIFT_PAG_NBINS)
			return false;
		elide_b = (int) tag;
	}
	else if (codec != SIFT_SOA_CODEC_RAW)
		return false;
	present = sift_soa_get_present(&sp, n, &np);
	if (present == NULL)
		return false;
	bv = np > 0 ? palloc_array(uint64, np) : NULL;
	for (int b = 0; b < SIFT_PAG_NBINS; b++)
	{
		if (b == elide_b)
			continue;
		if (np > 0 && !sift_soa_get_sub_vec(&sp, np, false, bv))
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
	if (elide_b >= 0 && np > 0)
	{
		for (uint32 i = 0; i < n; i++)
		{
			SiftPreaggGroupHdr *grp;
			SiftPreaggBins *bs;
			uint64		sum = 0;

			if (!present[i])
				continue;
			grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);
			bs = (SiftPreaggBins *) sift_pag_bins(cd, grp);
			for (int b = 0; b < SIFT_PAG_NBINS; b++)
				if (b != elide_b)
					sum += bs->n[b];
			if (sum > grp->row_count || grp->row_count - sum > UINT32_MAX)
			{
				pfree(bv);
				pfree(present);
				return false;
			}
			bs->n[elide_b] = (uint32) (grp->row_count - sum);
		}
	}
	if (bv != NULL)
		pfree(bv);
	pfree(present);
	return sift_span_empty(sp);
}

bool
sift_soa_ensure_aos_bins(const SiftPreaggCubeDesc *cd, const SoaStreamEntry *ent, uint32 nent,
						 const uint8 *payload, bool *verified, uint32 n,
						 char *aos_dst, bool *decoded_bins)
{
	const SoaStreamEntry *se = NULL;

	if (*decoded_bins)
		return true;
	if (!sift_soa_resolve_stream(ent, nent, payload, SIFT_SOA_STR_BINS, &se, verified))
		return false;
	if (se != NULL && !unpack_bins_stream(cd, payload + se->off, se->len, se->codec, n, aos_dst))
		return false;
	*decoded_bins = true;
	return true;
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
	present = sift_soa_get_present(&sp, n, &np);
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
	if (!sift_soa_get_sub_vec(&sp, np, false, modes))
		goto fail;
	for (uint32 p = 0; p < np; p++)
	{
		if (modes[p] != SIFT_PDIST_INLINE_I64)
			all_inline_i64 = false;
		if (modes[p] != SIFT_PDIST_INLINE_U32)
			all_inline_u32 = false;
	}
	if (!sift_soa_get_sub_vec(&sp, np, all_inline_i64, offs))
		goto fail;
	if (!all_inline_i64 && !all_inline_u32 && !sift_soa_get_sub_vec(&sp, np, false, lens))
		goto fail;
	if (!all_inline_u32 && !sift_soa_get_sub_vec(&sp, np, false, cnts))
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
	present = sift_soa_get_present(&sp, n, NULL);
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

bool
sift_soa_resolve_stream(const SoaStreamEntry *ent, uint32 nent, const uint8 *payload,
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

	if (!sift_soa_resolve_stream(ent, nent, payload, SIFT_SOA_STR_ROWS, &se, verified))
		goto fail;
	if (se != NULL && !sift_soa_decode_u64(se->codec, payload + se->off, se->len, n, false, rows))
		goto fail;

	if (!sift_soa_resolve_stream(ent, nent, payload, SIFT_SOA_STR_FLAGS, &se, verified))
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
		if (!sift_soa_resolve_stream(ent, nent, payload, (uint8) SIFT_SOA_STR_DIM(d), &se, verified))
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
			if (!sift_soa_resolve_stream(ent, nent, payload, (uint8) SIFT_SOA_STR_MEAS(m), &se, verified))
				goto fail;
			marr = soa_dst != NULL ? (soa_dst->meas[m] + cell_base) : palloc_array(SiftPreaggMeasure, n);
			if (!sift_soa_unpack_meas_stream(cd, se != NULL ? payload + se->off : NULL,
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
				if (!sift_soa_ensure_aos_bins(cd, ent, nent, payload, verified, n, aos_dst, &decoded_bins))
					goto fail;
			}
			if ((cd->flags & SIFT_PCUBE_PER_FACT) && (spec == NULL || spec->need_fact))
			{
				if (!sift_soa_resolve_stream(ent, nent, payload, SIFT_SOA_STR_FACT, &se, verified))
					goto fail;
				if (se != NULL)
				{
					if (se->codec == SIFT_SOA_CODEC_FACT_SOA)
					{
						if (!sift_soa_unpack_fact_columns(cd, payload + se->off, se->len, n, rows, ent, nent,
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
				if (!sift_soa_resolve_stream(ent, nent, payload, SIFT_SOA_STR_SKETCH, &se, verified))
					goto fail;
				if (se != NULL && !unpack_sketch_stream(cd, payload + se->off, se->len, n, aos_dst))
					goto fail;
			}
			for (uint32 slot = 0; slot < nd; slot++)
			{
				if (spec != NULL && !(spec->dist_mask & (UINT64_C(1) << slot)))
					continue;
				if (!sift_soa_resolve_stream(ent, nent, payload, (uint8) SIFT_SOA_STR_DIST(slot), &se, verified))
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
	if (!sift_soa_slice_is_blocks(slice_kind))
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
		if (!sift_preagg_soa_parse_block_dir(cd, dsp.ptr, (uint32) dsp.len, slice_kind, nblocks, payload_len, metas))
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

		sift_preagg_soa_filter_blocks(cd, metas, nblocks, sp.ptr, spec, keep);
		for (uint32 b = 0; b < nblocks; b++)
		{
			if (keep[b])
			{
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
	SIFT_PREAGG_RSTAT_ADD(soa_cells_decoded, kept_cells);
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

static uint64
lead_key_runs(const int64 *keys, const uint32 *u32_keys, const uint16 *null_mask, uint32 n)
{
	uint64		runs = n > 0;

	for (uint32 i = 1; i < n; i++)
	{
		const bool	null = null_mask != NULL && (null_mask[i] & 1u);
		const bool	prev_null = null_mask != NULL && (null_mask[i - 1] & 1u);
		const int64 cur = u32_keys != NULL ? (int64) u32_keys[i] : keys[i];
		const int64 prev = u32_keys != NULL ? (int64) u32_keys[i - 1] : keys[i - 1];

		runs += null != prev_null || (!null && cur != prev);
	}
	return runs;
}

static uint64
row_slice_lead_keys(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n)
{
	const uint32 csize = sift_pag_cell_size(cd);
	uint64		runs = n > 0;

	for (uint32 i = 1; i < n; i++)
	{
		const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);
		const SiftPreaggGroupHdr *prev = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) (i - 1) * csize);
		const bool	null = (grp->dim_null_mask & 1u) != 0;
		const bool	prev_null = (prev->dim_null_mask & 1u) != 0;

		runs += null != prev_null || (!null && grp->keys[0] != prev->keys[0]);
	}
	return runs;
}

/*
 * Count the decode blocks of one granule slice and the distinct leading-dimension keys in each block, summed.
 * Cells sort by their dimensions, so a block holds a run of leading keys and a read bounded on those keys
 * decodes every block holding one of them.
 */
bool
sift_preagg_soa_gran_lead_keys(const SiftPreaggCubeDesc *cd, const void *wire, uint64 wlen,
							   uint64 *nblocks_out, uint64 *lead_keys_out)
{
	SiftSpan	sp = sift_span_make(wire, (size_t) wlen);
	uint8		slice_kind;
	uint32		nblocks = 0,
				total_cells = 0,
				dir_len = 0,
				max_block = 0;
	SiftPreaggSoaBlockMeta *metas;
	SiftPreaggReadSpec spec = {.dim_mask = 1,.soa_only = true};
	SiftPreaggSoaGran soa = {0};
	const bool	is_dict = cd->ndims > 0 && sift_preagg_dict_dim(cd->dim_kind[0]);
	void	   *dim_buf;
	bool		ok = true;

	if (wlen == 0 || cd->ndims == 0)
		return true;
	if (!sift_span_try_read_u8(&sp, &slice_kind))
		return false;
	if (slice_kind == SIFT_SOA_SLICE_ROW)
	{
		void	   *cells = NULL;
		uint32		n = 0;

		if (!sift_preagg_gran_unpack(cd, sp.ptr, sp.len, &cells, &n))
			return false;
		*nblocks_out += 1;
		*lead_keys_out += row_slice_lead_keys(cd, cells, n);
		if (cells != NULL)
			pfree(cells);
		return true;
	}
	if (!sift_soa_slice_is_blocks(slice_kind) ||
		!sift_span_try_read_varint32(&sp, &nblocks) || nblocks == 0 ||
		!sift_span_try_read_varint32(&sp, &total_cells) || total_cells == 0 ||
		!sift_span_try_read_varint32(&sp, &dir_len) || dir_len > sp.len)
		return false;
	metas = palloc_array(SiftPreaggSoaBlockMeta, nblocks);
	if (!sift_preagg_soa_parse_block_dir(cd, sp.ptr, dir_len, slice_kind, nblocks, (uint32) (sp.len - dir_len), metas))
	{
		pfree(metas);
		return false;
	}
	if (slice_kind == SIFT_SOA_SLICE_SEEK_BLOCKS)
	{
		for (uint32 b = 0; b < nblocks; b++)
			*lead_keys_out += (uint64) metas[b].nlead_keys + ((metas[b].has_null_mask & 1u) != 0 ? 1u : 0u);
		*nblocks_out += nblocks;
		pfree(metas);
		return true;
	}
	for (uint32 b = 0; b < nblocks; b++)
		if (metas[b].ncells > max_block)
			max_block = metas[b].ncells;
	if (max_block == 0 || max_block > total_cells)
	{
		if (max_block == 0)
			*nblocks_out += nblocks;
		pfree(metas);
		return max_block == 0;
	}
	soa.ncells = max_block;
	soa.row_count = palloc_array(uint64, max_block);
	dim_buf = palloc((size_t) max_block * (is_dict ? sizeof(uint32) : sizeof(int64)));
	if (is_dict)
		soa.dim_u32[0] = dim_buf;
	else
		soa.dim_i64[0] = dim_buf;
	for (uint32 b = 0, base = 0; ok && b < nblocks; base += metas[b].ncells, b++)
	{
		ok = (uint64) base + metas[b].ncells <= total_cells &&
			soa_decode_block(cd, sp.ptr + dir_len + metas[b].block_off, metas[b].block_len, metas[b].ncells,
							 &spec, NULL, &soa, 0);
		if (ok)
			*lead_keys_out += lead_key_runs(soa.dim_i64[0], soa.dim_u32[0], soa.dim_null_mask, metas[b].ncells);
	}
	*nblocks_out += nblocks;
	pfree(metas);
	pfree(soa.row_count);
	pfree(dim_buf);
	if (soa.dim_null_mask != NULL)
		pfree(soa.dim_null_mask);
	if (soa.grp_flags != NULL)
		pfree(soa.grp_flags);
	return ok;
}
