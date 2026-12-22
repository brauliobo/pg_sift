/*
 * col/f2/preagg/v2_soa_pack.c - PAG2 v8 columnar (SoA) cube block encoder
 * with adaptive 512..2048-cell blocking, zone maps, per-stream codecs,
 * shared stream aliasing, and per-stream CRC32C.
 */
/* check-memory: allow-allocs bounded per-block columnar encode buffers (<= 2048 cells/block) */
#include "core/host.h"

#include "port/pg_crc32c.h"

#include "col/f2/preagg/v2_soa_int.h"
#include "core/bounds.h"
#include "core/page_io.h"
#include "core/sift.h"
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
				  int m, uint64 *v0, int field, bool is_signed, bool allow_exc, SiftPartBuf *out)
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
	sift_soa_put_sub_vec(out, v0, n, is_signed, allow_exc);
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
			sift_soa_pack_float_meas(pms, n, rows, out);
		pfree(pms);
		return;
	}
	{
		uint64	   *cnt = palloc_array(uint64, n);
		uint64	   *flg = palloc_array(uint64, n);
		uint8		mflags = 0;
		bool		any_nondefault = false;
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
		if (all_singleton)
			mflags |= SIFT_SOA_MEAS_SINGLETON;
		if (any_wide)
			mflags |= SIFT_SOA_MEAS_HAS_SUM_HI;
		if (any_scale)
			mflags |= SIFT_SOA_MEAS_HAS_SCALE;
		sift_soa_put_meas_head(out, mflags, cnt, flg, n, rows);

		v0 = palloc_array(uint64, n);
		if (any_scale)
		{
			for (uint32 i = 0; i < n; i++)
			{
				const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);

				v0[i] = sift_pag_measure(cd, grp, m)->scale;
			}
			sift_soa_put_sub_vec(out, v0, n, false, false);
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

static uint8
pack_bins_stream(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n, const uint64 *rows, SiftPartBuf *out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	uint8	   *present = palloc0_array(uint8, n);
	uint32		np = 0;
	bool		sum_eq_rows = true;
	uint32		bmin[SIFT_PAG_NBINS];
	uint32		bmax[SIFT_PAG_NBINS] = {0};
	int			elide_b = -1;

	sift_phase_visit(sift_resource_id(col_preagg_soa_codec, pack_bins_visits, count));
	for (int b = 0; b < SIFT_PAG_NBINS; b++)
		bmin[b] = UINT32_MAX;
	for (uint32 i = 0; i < n; i++)
	{
		const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);
		const SiftPreaggBins *bs = sift_pag_bins(cd, grp);

		if (sift_pag_bins_nonzero(bs))
		{
			present[i] = 1;
			np++;
			if (sum_eq_rows && !sift_soa_bins_track_elide(bs, rows[i], bmin, bmax))
				sum_eq_rows = false;
		}
	}
	if (np == 0)
	{
		pfree(present);
		return SIFT_SOA_CODEC_RAW;
	}
	if (sum_eq_rows)
	{
		elide_b = sift_soa_bins_pick_elide(bmin, bmax);
		sift_pag_put_u8(out, (uint8) elide_b);
	}
	sift_soa_put_bitmap(present, n, out);
	{
		uint64	   *bv = palloc_array(uint64, np);

		for (int b = 0; b < SIFT_PAG_NBINS; b++)
		{
			uint32		p = 0;

			if (b == elide_b)
				continue;
			for (uint32 i = 0; i < n; i++)
				if (present[i])
				{
					const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);

					bv[p++] = sift_pag_bins(cd, grp)->n[b];
				}
			sift_soa_put_sub_vec(out, bv, np, false, false);
		}
		pfree(bv);
	}
	pfree(present);
	return elide_b >= 0 ? SIFT_SOA_CODEC_BINS_ELIDE : SIFT_SOA_CODEC_RAW;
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
		sift_soa_put_sub_vec(out, modes, np, false, false);
		sift_soa_put_sub_vec(out, offs, np, all_inline_i64, false);
		if (!all_inline_i64 && !all_inline_u32)
			sift_soa_put_sub_vec(out, lens, np, false, false);
		if (!all_inline_u32)
			sift_soa_put_sub_vec(out, cnts, np, false, false);
		pfree(modes);
		pfree(offs);
		pfree(lens);
		pfree(cnts);
	}
	pfree(present);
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

static inline bool
soa_seek_dim_eligible(SiftPreaggDimKind kind)
{
	return kind == SIFT_PDIM_INT64 || kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32;
}

static bool
soa_gran_use_seek_blocks(const SiftPreaggCubeDesc *cd, const void *cells, uint32 ncells)
{
	const uint32 csize = sift_pag_cell_size(cd);
	bool		have_prev = false;
	int64		prev_kv = 0;
	uint32		runs = 0;

	if (sift_format_version < SIFT_F2_FMT_2_4 || !sift_f24_ext_write_allowed())
		return false;
	if (cd->ndims < 1 || !soa_seek_dim_eligible((SiftPreaggDimKind) cd->dim_kind[0]) ||
		ncells < 2u * SIFT_PAG_SOA_BLK_MIN)
		return false;
	for (uint32 i = 0; i < ncells; i++)
	{
		const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize);

		if (grp->dim_null_mask & 1u)
			continue;
		if (!have_prev || grp->keys[0] != prev_kv)
		{
			prev_kv = grp->keys[0];
			have_prev = true;
			runs++;
		}
	}
	/* Only split into 64-cell micro-blocks when many sparse leading keys share each 512-cell block. */
	return runs >= SIFT_PAG_SOA_SEEK_MIN_KEYS && (uint64) runs * 16u >= (uint64) ncells;
}

static void
soa_pack_block(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n,
			   bool emit_seek, SiftPreaggSoaBlockMeta *meta,
			   SiftPartBuf *seek_buf, SiftPartBuf *out)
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
		const uint8 c = sift_soa_encode_u64(rows, n, false, false, &tmp);

		bw_add_stream(&bw, SIFT_SOA_STR_ROWS, c, 0, tmp.data, (uint32) tmp.len);
		tmp.len = 0;
	}
	{
		const uint8 c = sift_soa_encode_u64(flags_vec, n, false, false, &tmp);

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
		bool		lead_sorted = true;
		uint32		nlead = 0;
		int64		prev_kv = 0;
		int64		sk_keys[SIFT_PAG_SOA_MICRO_MAX];
		uint32		sk_cnt[SIFT_PAG_SOA_MICRO_MAX];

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
				if (d == 0 && emit_seek)
				{
					meta->lead_bloom |= sift_soa_lead_bloom_bits(kv);
					if (!have_val)
					{
						nlead = 1;
						prev_kv = kv;
						if (n <= SIFT_PAG_SOA_MICRO_MAX)
						{
							sk_keys[0] = kv;
							sk_cnt[0] = 1;
						}
					}
					else if (uns ? ((uint64) kv < (uint64) prev_kv) : (kv < prev_kv))
					{
						lead_sorted = false;
						nlead++;
						prev_kv = kv;
					}
					else if (kv != prev_kv)
					{
						if (lead_sorted && nlead < SIFT_PAG_SOA_MICRO_MAX)
						{
							sk_keys[nlead] = kv;
							sk_cnt[nlead] = 1;
						}
						nlead++;
						prev_kv = kv;
					}
					else if (lead_sorted && nlead > 0 && nlead <= SIFT_PAG_SOA_MICRO_MAX)
						sk_cnt[nlead - 1]++;
				}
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
		if (d == 0 && emit_seek && have_val)
		{
			meta->has_lead_bloom = true;
			meta->nlead_keys = nlead;
			if (!(meta->has_null_mask & 1u) && lead_sorted &&
				nlead >= 1 && nlead <= n / 2u && n <= SIFT_PAG_SOA_MICRO_MAX)
			{
				const uint64 sstart = seek_buf->len;

				sift_pag_put_varint(seek_buf, sk_cnt[0]);
				for (uint32 k = 1; k < nlead; k++)
				{
					sift_pag_put_varint(seek_buf, (uint64) sk_keys[k] - (uint64) sk_keys[k - 1]);
					sift_pag_put_varint(seek_buf, sk_cnt[k]);
				}
				meta->seek_off = (uint32) sstart;
				meta->seek_len = (uint32) (seek_buf->len - sstart);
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
			const uint8 c = sift_soa_encode_u64(dim_vecs[d], n, !uns, false, &tmp);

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
		uint8		bcodec = pack_bins_stream(cd, cells, n, rows, &tmp);

		if (tmp.len > 0)
			bw_add_stream(&bw, SIFT_SOA_STR_BINS, bcodec, 0, tmp.data, (uint32) tmp.len);
		tmp.len = 0;
	}
	if (cd->flags & SIFT_PCUBE_PER_FACT)
	{
		sift_soa_pack_fact_columns(cd, cells, n, rows, &tmp);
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
	bool		use_seek;
	uint32		blk_min;
	uint32		blk_max;
	uint32		target;
	uint32		nblocks = 0;
	uint32		bcap;
	SiftPreaggSoaBlockMeta *metas;
	SiftPartBuf payload = {0};
	SiftPartBuf seek_buf = {0};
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
	use_seek = soa_gran_use_seek_blocks(cd, cells, ncells);
	if (use_seek)
	{
		blk_min = SIFT_PAG_SOA_MICRO_MIN;
		blk_max = SIFT_PAG_SOA_MICRO_MAX;
		target = SIFT_PAG_SOA_MICRO_MIN;
	}
	else
	{
		const uint32 est_bpc = 4u + (uint32) cd->ndims * 2u + (uint32) cd->nmeasures * 5u +
			(cd->bin_meas != 0 ? 4u : 0u) + (uint32) cd->ndistinct * 4u;

		blk_min = SIFT_PAG_SOA_BLK_MIN;
		blk_max = SIFT_PAG_SOA_BLK_MAX;
		target = SIFT_PAG_SOA_BLK_TARGET_BYTES / Max(est_bpc, 1u);
		target = Max(blk_min, Min(blk_max, target));
	}
	bcap = (ncells + blk_min - 1u) / blk_min + 1u;
	metas = palloc_array(SiftPreaggSoaBlockMeta, bcap);

	while (pos < ncells)
	{
		uint32		rem = ncells - pos;
		uint32		take = rem <= blk_max && rem <= target + blk_min / 2u ?
			rem : Min(rem, target);
		SiftPreaggSoaBlockMeta *bm;

		if (nblocks == bcap)
		{
			bcap *= 2u;
			metas = repalloc_array(metas, SiftPreaggSoaBlockMeta, bcap);
		}
		bm = &metas[nblocks++];
		soa_pack_block(cd, (const char *) cells + (uint64) pos * csize, take,
					   use_seek, bm, &seek_buf, &payload);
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
			if (use_seek && !(bm->all_null_mask & 1u))
			{
				sift_part_buf_append(&dir, &bm->lead_bloom, sizeof(bm->lead_bloom));
				sift_pag_put_varint(&dir, bm->nlead_keys);
				sift_pag_put_u8(&dir, bm->seek_len > 0 ? UINT8_C(1) : UINT8_C(0));
				if (bm->seek_len > 0)
					sift_part_buf_append(&dir, seek_buf.data + bm->seek_off, bm->seek_len);
			}
		}
	}

	sift_pag_put_u8(out, use_seek ? SIFT_SOA_SLICE_SEEK_BLOCKS : SIFT_SOA_SLICE_BLOCKS);
	sift_pag_put_varint(out, nblocks);
	sift_pag_put_varint(out, ncells);
	sift_pag_put_varint(out, dir.len);
	sift_part_buf_append(out, dir.data, dir.len);
	sift_part_buf_append(out, payload.data, payload.len);

	sift_part_buf_free(&dir);
	sift_part_buf_free(&seek_buf);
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
	if (!sift_soa_slice_is_blocks(slice_kind))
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

void
sift_preagg_gran_nulls_add(SiftPreaggGranNulls *out, uint16 mask)
{
	sift_phase_visit(sift_resource_id(col_preagg_null_patterns, gran_nulls_add_visits, count));
	out->pat[1] |= mask;
	if (mask == 0)
	{
		out->n |= SIFT_PAG_NULLS_HAS_ZERO;
		out->pat[0] = 0;
		return;
	}
	if ((out->n & SIFT_PAG_NULLS_HAS_ZERO) != 0)
		return;
	if ((out->n & ~SIFT_PAG_NULLS_HAS_ZERO) == 0)
		out->pat[0] = mask, out->n = 1;
	else
		out->pat[0] &= mask;
}

static void
cube_nulls(const SiftPreaggCubeDesc *cd, uint32 ng, const uint32 *first, const SiftPartBuf *cells, SiftPreaggGranNulls *out)
{
	sift_phase_visit(sift_resource_id(col_preagg_null_patterns, cube_nulls_visits, count));
	for (uint32 g = 0; g < ng; g++)
		for (uint32 c = first[g]; c < first[g + 1]; c++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells->data, c);

			if (grp->row_count != 0)
				sift_preagg_gran_nulls_add(&out[g], grp->dim_null_mask);
		}
}

void
sift_preagg_cube_nulls(const SiftPreaggCubeDesc *cd, const char *cells, uint32 n, SiftPreaggGranNulls *out)
{
	const uint32 first[2] = {0, n};
	const SiftPartBuf buf = {.data = (char *) cells};

	cube_nulls(cd, 1, first, &buf, out);
}

/* Cube k as a per_fact rollup of cube 0 without the cells it can take from it (rollup_elide.c) */
static bool
rollup_elided(const SiftPreaggCubeDesc *cube, const SiftPreaggSketchSpec (*sketches)[SIFT_PREAGG_MAX_SKETCHES], int k,
			  uint32 ng, uint32 *const *first, const SiftPartBuf *cells, const SiftPartBuf *dist,
			  SiftPartBuf *out, uint32 *out_first)
{
	return sift_preagg_rollup_elidable(&cube[0], &cube[k]) &&
		(cube[k].nsketches == 0 ||
		 (sketches != NULL && memcmp(sketches[0], sketches[k], cube[k].nsketches * sizeof(SiftPreaggSketchSpec)) == 0)) &&
		sift_preagg_rollup_elide(&cube[0], first[0], &cells[0], &cube[k], first[k], &cells[k], ng, dist, out, out_first);
}

void *
sift_preagg_v2_assemble(int ncubes, const SiftPreaggCubeDesc *cube,
						const SiftPreaggSketchSpec (*sketches)[SIFT_PREAGG_MAX_SKETCHES], uint32 ng, uint32 flags,
						uint32 *const *first, const SiftPartBuf *cells, const SiftPartBuf *dist, uint64 *len)
{
	SiftPartBuf packed[SIFT_PREAGG_MAX_CUBES] = {{0}};
	uint32	   *wdir[SIFT_PREAGG_MAX_CUBES] = {0};
	SiftPreaggCubeDesc cd[SIFT_PREAGG_MAX_CUBES];
	SiftPreaggGranNulls *nulls = palloc0_array(SiftPreaggGranNulls, (Size) ncubes * ng);
	const bool	use_soa = sift_preagg_soa_should_use(ncubes, ng, first);
	SiftPartBuf elided_cells = {0};
	uint32	   *elided_first = palloc_array(uint32, (Size) ng + 1);

	for (int k = 0; k < ncubes; k++)
	{
		const bool	elided = k > 0 && rollup_elided(cube, sketches, k, ng, first, cells, dist, &elided_cells, elided_first);
		const SiftPartBuf *kcells = elided ? &elided_cells : &cells[k];
		const uint32 *kfirst = elided ? elided_first : first[k];

		cd[k] = cube[k];
		cube_nulls(&cube[k], ng, first[k], &cells[k], nulls + (uint64) k * ng);
		cd[k].flags = (uint8) ((cd[k].flags & ~SIFT_PCUBE_ROLLUP_ELIDED) | (elided ? SIFT_PCUBE_ROLLUP_ELIDED : 0));
		wdir[k] = palloc_array(uint32, (Size) ng + 1);
		if (use_soa)
			sift_preagg_soa_cube_pack(&cd[k], ng, kfirst, kcells, wdir[k], &packed[k]);
		else
			sift_preagg_cube_pack(&cd[k], ng, kfirst, kcells, wdir[k], &packed[k]);
		if (elided)
			sift_part_buf_free(&elided_cells);
	}
	pfree(elided_first);
	return sift_preagg_v2_assemble_packed(ncubes, cd, sketches, ng, flags, use_soa, wdir, packed, nulls, dist, len);
}

void *
sift_preagg_v2_assemble_packed(int ncubes, const SiftPreaggCubeDesc *cube,
							   const SiftPreaggSketchSpec (*sketches)[SIFT_PREAGG_MAX_SKETCHES], uint32 ng, uint32 flags,
							   bool use_soa, uint32 *const *wdir, SiftPartBuf *packed, SiftPreaggGranNulls *nulls,
							   const SiftPartBuf *dist, uint64 *len)
{
	SiftPartBuf out = {0};
	SiftPreaggSecHdr hdr = {.magic = SIFT_PREAGG_MAGIC,.version = SIFT_PREAGG_VERSION,.ncubes = (uint16) ncubes,.ngranules = ng,
	.flags = flags | SIFT_PAG_HAS_DIM_NULLS | SIFT_PAG_HAS_DIM_NULLS_ZERO | SIFT_PAG_HAS_DIM_NULLS_ANY};
	SiftPreaggCubeDesc cd[SIFT_PREAGG_MAX_CUBES];
	uint64		at = sizeof(hdr) + (uint64) ncubes * (sizeof(SiftPreaggCubeDesc) + ng * sizeof(SiftPreaggGranNulls));

	sift_phase_visit(sift_resource_id(col_preagg_null_patterns, assemble_visits, count));
	hdr.cubes_off = sizeof(hdr);
	for (int k = 0; k < ncubes; k++)
	{

		cd[k] = cube[k];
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
	{
		bool		has_seek = false;

		for (int k = 0; k < ncubes && !has_seek; k++)
			for (uint32 g = 0; g < ng; g++)
				if (wdir[k][g] < wdir[k][g + 1] &&
					(uint8) packed[k].data[wdir[k][g]] == SIFT_SOA_SLICE_SEEK_BLOCKS)
				{
					has_seek = true;
					break;
				}
		hdr.version = has_seek ? SIFT_PREAGG_SEEK_VERSION : SIFT_PREAGG_SOA_VERSION;
	}
	hdr.dist_off = dist->len > 0 ? at : 0;
	sift_part_buf_reserve(&out, at + dist->len);
	sift_part_buf_append(&out, &hdr, sizeof(hdr));
	sift_part_buf_append(&out, cd, (uint64) ncubes * sizeof(SiftPreaggCubeDesc));
	sift_part_buf_append(&out, nulls, (uint64) ncubes * ng * sizeof(SiftPreaggGranNulls));
	pfree(nulls);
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
