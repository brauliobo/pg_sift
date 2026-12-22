/*
 * col/f2/preagg/v2_soa_prune.c - PAG2 v8/v9 columnar (SoA) block directory parser and
 * zone-map / Bloom / sparse-seek pruner: skips blocks or whole slices whose dimension bounds miss the read spec.
 */
/* check-memory: allow-allocs bounded per-slice block directory (one meta a block) */
#include "core/host.h"

#include "col/f2/preagg/v2_soa_int.h"
#include "core/simd_kern.h"
#include "core/span.h"
#include "core/varint.h"

static inline int64
soa_ord_key(int64 key, bool uns)
{
	return uns ? (int64) ((uint64) key ^ (UINT64_C(1) << 63)) : key;
}

static bool
soa_spans_overlap_vec(const int64 *span_lo, const int64 *span_hi, uint16 nspans,
					  int64 lo, int64 hi, bool uns,
					  bool check_bloom, uint64 lead_bloom)
{
	const int64 lo_ord = soa_ord_key(lo, uns);
	const int64 hi_ord = soa_ord_key(hi, uns);

	for (uint16 base = 0; base < nspans; base += 64u)
	{
		const uint32 cnt = Min((uint32) (nspans - base), 64u);
		int64		slo[64 + SIFT_COL_PAD / sizeof(int64)];
		int64		shi[64 + SIFT_COL_PAD / sizeof(int64)];
		uint64		keep[SIFT_COL_SELWORDS];

		if (uns)
		{
			for (uint32 i = 0; i < cnt; i++)
			{
				slo[i] = soa_ord_key(span_lo[base + i], true);
				shi[i] = soa_ord_key(span_hi[base + i], true);
			}
		}
		else
		{
			memcpy(slo, span_lo + base, (size_t) cnt * sizeof(int64));
			memcpy(shi, span_hi + base, (size_t) cnt * sizeof(int64));
		}
		sift_colk->zone_range(slo, shi, cnt, lo_ord, hi_ord, keep);
		if (keep[0] == 0)
			continue;
		if (!check_bloom)
			return true;
		for (uint64 m = keep[0]; m != 0; m &= m - 1u)
		{
			const uint16 s = (uint16) (base + (uint32) __builtin_ctzll(m));

			if (span_lo[s] == span_hi[s])
			{
				const uint64 bits = sift_soa_lead_bloom_bits(span_lo[s]);

				if ((lead_bloom & bits) != bits)
					continue;
			}
			return true;
		}
	}
	return false;
}

static bool
soa_key_matches_bound(int64 key, bool uns, const SiftPreaggDimBound *b)
{
	if (b->has_lo && (uns ? ((uint64) key < (uint64) b->lo) : (key < b->lo)))
		return false;
	if (b->has_hi && (uns ? ((uint64) key > (uint64) b->hi) : (key > b->hi)))
		return false;
	if (b->nspans > 0 && b->span_lo != NULL && b->span_hi != NULL)
	{
		if (b->nspans >= 8u)
			return soa_spans_overlap_vec(b->span_lo, b->span_hi, b->nspans, key, key, uns, false, 0);
		for (uint16 s = 0; s < b->nspans; s++)
		{
			const bool	lo_ok = uns ? ((uint64) key >= (uint64) b->span_lo[s]) : (key >= b->span_lo[s]);
			const bool	hi_ok = uns ? ((uint64) key <= (uint64) b->span_hi[s]) : (key <= b->span_hi[s]);

			if (lo_ok && hi_ok)
				return true;
		}
		return false;
	}
	return true;
}

static bool
soa_seek_matches_bound(const SiftPreaggSoaBlockMeta *bm, const uint8 *dir_buf,
					   bool uns, const SiftPreaggDimBound *b)
{
	SiftSpan	sp = sift_span_make(dir_buf + bm->seek_off, bm->seek_len);
	int64		cur = bm->min_key[0];
	uint32		cnt = 0;

	if (!sift_span_try_read_varint32(&sp, &cnt))
		return true;
	if (soa_key_matches_bound(cur, uns, b))
		return true;
	for (uint32 k = 1; k < bm->nlead_keys; k++)
	{
		uint64		delta = 0;

		if (!sift_span_try_read_varint(&sp, &delta) || !sift_span_try_read_varint32(&sp, &cnt))
			return true;
		cur = (int64) ((uint64) cur + delta);
		if (soa_key_matches_bound(cur, uns, b))
			return true;
	}
	return false;
}

bool
sift_preagg_soa_block_matches(const SiftPreaggCubeDesc *cd,
							  const SiftPreaggSoaBlockMeta *bm,
							  const uint8 *dir_buf,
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

			if (b->nspans >= 8u)
				any = soa_spans_overlap_vec(b->span_lo, b->span_hi, b->nspans,
											bm->min_key[d], bm->max_key[d], uns,
											d == 0 && bm->has_lead_bloom, bm->lead_bloom);
			else
				for (uint16 s = 0; s < b->nspans; s++)
			{
				const bool	lo_ok = uns ? ((uint64) bm->max_key[d] >= (uint64) b->span_lo[s]) : (bm->max_key[d] >= b->span_lo[s]);
				const bool	hi_ok = uns ? ((uint64) bm->min_key[d] <= (uint64) b->span_hi[s]) : (bm->min_key[d] <= b->span_hi[s]);

				if (lo_ok && hi_ok)
				{
					if (d == 0 && bm->has_lead_bloom && b->span_lo[s] == b->span_hi[s])
					{
						const uint64 bits = sift_soa_lead_bloom_bits(b->span_lo[s]);

						if ((bm->lead_bloom & bits) != bits)
							continue;
					}
					any = true;
					break;
				}
			}
			if (!any)
				return false;
		}
		else if (d == 0 && bm->has_lead_bloom && b->has_lo && b->has_hi && b->lo == b->hi)
		{
			const uint64 bits = sift_soa_lead_bloom_bits(b->lo);

			if ((bm->lead_bloom & bits) != bits)
				return false;
		}
		if (d == 0 && bm->seek_len > 0 && dir_buf != NULL &&
			(b->has_lo || b->has_hi || b->nspans > 0))
		{
			if (!soa_seek_matches_bound(bm, dir_buf, uns, b))
				return false;
		}
	}
	return true;
}

void
sift_preagg_soa_filter_blocks(const SiftPreaggCubeDesc *cd,
							  const SiftPreaggSoaBlockMeta *metas,
							  uint32 nblocks,
							  const uint8 *dir_buf,
							  const SiftPreaggReadSpec *spec,
							  bool *keep)
{
	if (nblocks == 0)
		return;
	if (spec == NULL || spec->bound_mask == 0)
	{
		memset(keep, 1, nblocks);
		return;
	}
	memset(keep, 0, nblocks);
	for (uint32 base = 0; base < nblocks; base += 64u)
	{
		const uint32 cnt = Min(nblocks - base, 64u);
		uint64		alive = cnt == 64u ? ~UINT64_C(0) : ((UINT64_C(1) << cnt) - 1u);

		if (cnt >= 8u)
		{
			for (int d = 0; d < cd->ndims && alive != 0; d++)
			{
				const SiftPreaggDimBound *b;
				const bool	uns = sift_pag_dim_unsigned(cd->dim_kind[d]);
				int64		mn[64 + SIFT_COL_PAD / sizeof(int64)];
				int64		mx[64 + SIFT_COL_PAD / sizeof(int64)];
				uint64		zw[SIFT_COL_SELWORDS];
				uint64		all_null_bits = 0;
				int64		lo_ord,
							hi_ord;

				if (!(spec->bound_mask & (1u << d)))
					continue;
				b = &spec->dim_bound[d];
				if (b->require_null || (!b->has_lo && !b->has_hi))
					continue;
				lo_ord = b->has_lo ? soa_ord_key(b->lo, uns) : INT64_MIN;
				hi_ord = b->has_hi ? soa_ord_key(b->hi, uns) : INT64_MAX;
				for (uint32 i = 0; i < cnt; i++)
				{
					const SiftPreaggSoaBlockMeta *bm = &metas[base + i];

					if (bm->all_null_mask & (1u << d))
					{
						all_null_bits |= UINT64_C(1) << i;
						mn[i] = 0;
						mx[i] = 0;
					}
					else
					{
						mn[i] = soa_ord_key(bm->min_key[d], uns);
						mx[i] = soa_ord_key(bm->max_key[d], uns);
					}
				}
				if (lo_ord > hi_ord)
					zw[0] = 0;
				else
					sift_colk->zone_range(mn, mx, cnt, lo_ord, hi_ord, zw);
				alive &= b->require_nonnull ? (zw[0] & ~all_null_bits) : (zw[0] | all_null_bits);
			}
		}
		for (uint64 m = alive; m != 0; m &= m - 1u)
		{
			const uint32 idx = base + (uint32) __builtin_ctzll(m);

			if (sift_preagg_soa_block_matches(cd, &metas[idx], dir_buf, spec))
				keep[idx] = true;
		}
	}
}

bool
sift_preagg_soa_parse_block_dir(const SiftPreaggCubeDesc *cd, const uint8 *dir_buf, uint32 dir_len,
								uint8 slice_kind, uint32 nblocks, uint32 payload_len, SiftPreaggSoaBlockMeta *metas)
{
	const bool	has_seek = slice_kind == SIFT_SOA_SLICE_SEEK_BLOCKS;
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
			if (has_seek && !(bm->all_null_mask & 1u))
			{
				uint8		has_seek_idx = 0;

				if (!sift_span_try_read_bytes(sp, &bm->lead_bloom, sizeof(bm->lead_bloom)) ||
					!sift_span_try_read_varint32(sp, &bm->nlead_keys) ||
					bm->nlead_keys == 0 || bm->nlead_keys > bm->ncells ||
					!sift_span_try_read_u8(sp, &has_seek_idx) || has_seek_idx > 1u)
					return false;
				bm->has_lead_bloom = true;
				if (has_seek_idx == 1u)
				{
					const bool	uns = sift_pag_dim_unsigned(cd->dim_kind[0]);
					int64		cur = bm->min_key[0];
					uint32		cnt = 0;
					uint64		sum_cnt = 0;

					if ((bm->has_null_mask & 1u) != 0 || bm->nlead_keys > bm->ncells / 2u)
						return false;
					bm->seek_off = (uint32) (sp->ptr - dir_buf);
					if (!sift_span_try_read_varint32(sp, &cnt) || cnt == 0)
						return false;
					sum_cnt = cnt;
					for (uint32 k = 1; k < bm->nlead_keys; k++)
					{
						uint64		delta = 0;
						int64		next;

						if (!sift_span_try_read_varint(sp, &delta) || delta == 0 ||
							!sift_span_try_read_varint32(sp, &cnt) || cnt == 0)
							return false;
						next = (int64) ((uint64) cur + delta);
						if (uns ? ((uint64) next <= (uint64) cur) : (next <= cur))
							return false;
						cur = next;
						sum_cnt += cnt;
					}
					if (sum_cnt != bm->ncells || cur != bm->max_key[0])
						return false;
					bm->seek_len = (uint32) (sp->ptr - dir_buf) - bm->seek_off;
				}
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
	if (!sift_soa_slice_is_blocks(slice_kind) || !sift_span_try_read_varint32(&sp, &nblocks) || nblocks == 0 ||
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
		bool	   *keep;

		if (!sift_preagg_soa_parse_block_dir(cd, dsp.ptr, (uint32) dsp.len, slice_kind, nblocks, (uint32) (wlen - dir_off - dir_len), metas)) { pfree(metas); return false; }
		keep = palloc_array(bool, nblocks);
		sift_preagg_soa_filter_blocks(cd, metas, nblocks, dsp.ptr, spec, keep);
		for (uint32 b = 0; b < nblocks; b++)
			if (keep[b]) { kept_cells += metas[b].ncells; kept_blocks++; }
		pfree(keep);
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
