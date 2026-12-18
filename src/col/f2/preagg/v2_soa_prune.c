/*
 * col/f2/preagg/v2_soa_prune.c - PAG2 v8 columnar (SoA) block directory parser and
 * zone-map pruner: skips blocks or whole slices whose dimension bounds miss the read spec.
 */
/* check-memory: allow-allocs bounded per-slice block directory (one meta a block) */
#include "core/host.h"

#include "col/f2/preagg/v2_soa_int.h"
#include "core/span.h"
#include "core/varint.h"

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
