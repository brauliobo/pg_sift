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
		if (!get_sub_vec(&sp, n, true, v0))
		{
			pfree(v0);
			goto fail;
		}
		for (uint32 i = 0; i < n; i++)
			if (dst[i].count_nonnull > 0)
				dst[i].u.i.min_i = (int64) v0[i];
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
		else
		{
			if (!get_sub_vec(&sp, n, false, v0))
			{
				pfree(v0);
				goto fail;
			}
			for (uint32 i = 0; i < n; i++)
				if (dst[i].count_nonnull > 0)
					dst[i].u.i.max_i = (int64) ((uint64) dst[i].u.i.min_i + v0[i]);
			if (!get_sub_vec(&sp, n, true, v0))
			{
				pfree(v0);
				goto fail;
			}
			for (uint32 i = 0; i < n; i++)
				if (dst[i].count_nonnull > 0)
				{
					dst[i].u.i.sum_lo = (int64) v0[i];
					dst[i].u.i.sum_hi = dst[i].u.i.sum_lo < 0 ? -1 : 0;
				}
			if (mflags & SIFT_SOA_MEAS_HAS_SUM_HI)
			{
				if (!get_sub_vec(&sp, n, true, v0))
				{
					pfree(v0);
					goto fail;
				}
				for (uint32 i = 0; i < n; i++)
					if (dst[i].count_nonnull > 0)
						dst[i].u.i.sum_hi = (int64) v0[i];
			}
		}
		pfree(v0);
	}
	else
	{
		uint8	   *present = palloc_array(uint8, n);

		if (mflags & SIFT_SOA_MEAS_HAS_SPECIAL)
		{
			uint64	   *spv = palloc_array(uint64, n);

			if (!get_sub_vec(&sp, n, false, spv))
			{
				pfree(spv);
				pfree(present);
				goto fail;
			}
			for (uint32 i = 0; i < n; i++)
				dst[i].special = (uint32) spv[i];
			pfree(spv);
		}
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
	present = palloc_array(uint8, n);
	if (!sift_soa_get_bitmap(&sp, n, present))
	{
		pfree(present);
		return false;
	}
	for (uint32 i = 0; i < n; i++)
		np += present[i];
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
	present = palloc_array(uint8, n);
	if (!sift_soa_get_bitmap(&sp, n, present))
	{
		pfree(present);
		return false;
	}
	for (uint32 i = 0; i < n; i++)
		np += present[i];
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

static bool
unpack_fact_stream(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
				   uint32 n, char *aos_base)
{
	const uint32 csize = sift_pag_cell_size(cd);
	SiftSpan	sp = sift_span_make(data, len);
	uint8	   *present;

	if (len == 0)
		return true;
	present = palloc_array(uint8, n);
	if (!sift_soa_get_bitmap(&sp, n, present))
	{
		pfree(present);
		return false;
	}
	for (uint32 i = 0; i < n; i++)
	{
		uint8		fflags;
		SiftPreaggGroupHdr *grp;

		if (!present[i])
			continue;
		grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);
		if (!sift_span_try_read_varint(&sp, (uint64 *) sift_pag_fact_count(cd, grp)) ||
			!sift_span_try_read_u8(&sp, &fflags) || (fflags & ~7u) != 0)
		{
			pfree(present);
			return false;
		}
		if (fflags & SIFT_WFACT_HAS_MEAS)
		{
			uint32		fmmask;

			if (!sift_span_try_read_varint32(&sp, &fmmask) || (fmmask >> cd->nmeasures) != 0)
			{
				pfree(present);
				return false;
			}
			for (int m = 0; m < cd->nmeasures; m++)
				if (fmmask & (1u << m))
					if (!sift_pag_unpack_meas(&sp, (SiftPreaggMeasure *) sift_pag_fact_meas(cd, grp, m), true))
					{
						pfree(present);
						return false;
					}
		}
		if (fflags & SIFT_WFACT_HAS_BINS)
		{
			if (cd->bin_meas == 0 || !sift_pag_unpack_bins(&sp, (SiftPreaggBins *) sift_pag_fact_bins(cd, grp)))
			{
				pfree(present);
				return false;
			}
		}
		if (fflags & SIFT_WFACT_HAS_ENUM)
		{
			uint8		emask;
			SiftPreaggElemEnum *ee;
			uint32	   *nn;

			if (!(cd->flags & SIFT_PCUBE_ELEM_ENUM) ||
				!sift_span_try_read_u8(&sp, &emask) || (emask >> SIFT_PAG_ENUM_SLOTS) != 0)
			{
				pfree(present);
				return false;
			}
			ee = (SiftPreaggElemEnum *) sift_pag_fact_enum(cd, grp);
			nn = (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) ? (uint32 *) sift_pag_fact_enum_nn(cd, grp) : NULL;
			for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
				if (emask & (1u << s))
				{
					if (!sift_span_try_read_u64le(&sp, &ee->hash[s]) ||
						!sift_span_try_read_varint32(&sp, &ee->cnt[s]) ||
						(nn != NULL && !sift_span_try_read_varint32(&sp, &nn[s])))
					{
						pfree(present);
						return false;
					}
				}
		}
	}
	pfree(present);
	return sift_span_empty(sp);
}

static bool
unpack_sketch_stream(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
					 uint32 n, char *aos_base)
{
	const uint32 csize = sift_pag_cell_size(cd);
	SiftSpan	sp = sift_span_make(data, len);
	uint8	   *present;

	if (len == 0)
		return true;
	present = palloc_array(uint8, n);
	if (!sift_soa_get_bitmap(&sp, n, present))
	{
		pfree(present);
		return false;
	}
	for (uint32 i = 0; i < n; i++)
	{
		uint32		smask;
		SiftPreaggGroupHdr *grp;

		if (!present[i])
			continue;
		grp = (SiftPreaggGroupHdr *) (aos_base + (uint64) i * csize);
		if (!sift_span_try_read_varint32(&sp, &smask) || (smask >> cd->nsketches) != 0)
		{
			pfree(present);
			return false;
		}
		for (int s = 0; s < cd->nsketches; s++)
			if (smask & (1u << s))
			{
				SiftPreaggSketchRef *sr = (SiftPreaggSketchRef *) sift_pag_sketch(cd, grp, s);

				if (!sift_span_try_read_varint32(&sp, &sr->off) || !sift_span_try_read_varint32(&sp, &sr->len))
				{
					pfree(present);
					return false;
				}
			}
	}
	pfree(present);
	return sift_span_empty(sp);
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
	}
	return true;
}

static bool
parse_block_dir(const SiftPreaggCubeDesc *cd, SiftSpan *sp, uint32 nblocks,
				uint32 payload_len, SiftPreaggSoaBlockMeta *metas)
{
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
		}
		if (soa_dst == NULL)
			pfree(marr);
	}

	if (aos_dst != NULL)
	{
		if (cd->bin_meas != 0 && (spec == NULL || spec->need_bins))
		{
			if (!soa_resolve_stream(ent, nent, payload, SIFT_SOA_STR_BINS, &se, verified))
				goto fail;
			if (se != NULL && !unpack_bins_stream(cd, payload + se->off, se->len, n, aos_dst))
				goto fail;
		}
		if ((cd->flags & SIFT_PCUBE_PER_FACT) && (spec == NULL || spec->need_fact))
		{
			if (!soa_resolve_stream(ent, nent, payload, SIFT_SOA_STR_FACT, &se, verified))
				goto fail;
			if (se != NULL && !unpack_fact_stream(cd, payload + se->off, se->len, n, aos_dst))
				goto fail;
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
		if (!parse_block_dir(cd, &dsp, nblocks, payload_len, metas))
		{
			pfree(metas);
			return false;
		}
	}
	keep = palloc0_array(bool, nblocks);
	for (uint32 b = 0; b < nblocks; b++)
	{
		if (sift_preagg_soa_block_matches(cd, &metas[b], spec))
		{
			keep[b] = true;
			kept_cells += metas[b].ncells;
			SIFT_PREAGG_STAT_ADD(blocks_read, 1);
		}
		else
			SIFT_PREAGG_STAT_ADD(blocks_pruned, 1);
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
